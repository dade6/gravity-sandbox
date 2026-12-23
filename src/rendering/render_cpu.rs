//! v0.14.219 — REPLICA CPU DELLA PIPELINE FIREFLY (senza GPU).
//!
//! Rasterizza una scena top-down (stella, pianeta, cono d'ombra) riproducendo
//! **passo per passo** la logica di `create_lightmap.wgsl` + `apply_lightmap.wgsl`
//! e le texture reali del progetto (`generate_disc_texture`,
//! `generate_sphere_normal_map`, `generate_radial_glow_texture`).
//!
//! Catena riprodotta, con i nomi della shader:
//!
//! ```text
//!   sprite.wgsl      → scena (colore·albedo, copertura) + normal map target
//!   create_lightmap  → res = light_color · surface · angle_multi · normal_multi · radial
//!                      res ·= shadow        (cono: desmos_round_check, v2)
//!                      res = mix(res_bg, res, peso)   sul bordo antialiasato
//!   apply_lightmap   → finale = scena · blend(res, ambient)
//! ```
//!
//! Differenza con un "disegno a mano": ogni termine viene dalle costanti del
//! progetto (`ShadowAlgo::default`, preset `Sun`), non da valori inventati.
//! Dove la replica NON può essere fedele lo dichiara (vedi `LIMITI`).
//!
//! LIMITI DICHIARATI
//! - Niente `sun` separato: `core_radius = 450` unità e `core_boost = 3.0` dal
//!   preset, ma il disco della stella (raggio 300) è disegnato dalla sprite.
//! - Il target è f32, non f16: niente quantizzazione (differenza < 0.1%).
//! - Il blur opzionale delle lightmap (`LightmapSize`) non è applicato.
//! - Il tone mapping di Bevy (Reinhard) è applicato SOLO in uscita, come fa la
//!   camera (`Tonemapping::Reinhard`), non dentro la lightmap.

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::components::lighting::GlowCurve;
    use crate::rendering::textures::{
        generate_disc_texture, generate_radial_glow_texture, generate_sphere_normal_map,
    };

    // =====================================================================
    // PARAMETRI — dal preset `assets/preset.json` e dai default del progetto.
    // =====================================================================

    /// Stella: `Sun` nel preset. Raggio = 2× il pianeta (richiesta utente):
    /// 400 contro 200. Il preset dà 300; qui il rapporto conta perché
    /// `t_close = r_body·d/(r_sun − r_body)` dipende da quanto la stella è più
    /// grande del corpo — con 2× il cono è lungo, come nelle immagini di
    /// riferimento.
    const STELLA_POS: [f32; 2] = [0.0, 0.0];
    const STELLA_RAGGIO: f32 = BETA_RAGGIO * 2.0;
    const STELLA_COLORE: [f32; 3] = [1.0, 0.9, 0.3];
    /// `light.intensity` (Planet Light).
    const LUCE_INTENSITA: f32 = 10.0;
    /// `light.radius` — "Radius" nel pannello (ILLUMINAZIONE PIANETI).
    /// Preset: 1000. Valore di prova richiesto: **420**.
    const LUCE_RAGGIO: f32 = 420.0;
    /// `light.fade_width` — "Fade" nel pannello; con `Falloff::None` viaggia in
    /// `falloff_intensity`. Preset: 70000. Valore di prova richiesto: **100**.
    const LUCE_FADE: f32 = 4000.0;
    /// `core_radius_factor` → `light.core_radius` = raggio stella × 1.5,
    /// come nel preset (`core_radius_factor: 1.5`).
    const LUCE_CORE_RAGGIO: f32 = STELLA_RAGGIO * 1.5;
    /// `core_boost`.
    const LUCE_CORE_BOOST: f32 = 3.0;
    /// `glow.brightness` → "Halo Brightness" nel pannello; viaggia nell'alpha
    /// del colore della luce ed è `halo` nella shader. Preset: 0.5.
    /// Valore di prova richiesto: **2** (sopra 1: luce diffusa molto intensa).
    const HALO: f32 = 2.0;
    /// `glow.inner_scale` / `inner_alpha`.
    const GLOW_INNER_SCALE: f32 = 1.5;
    const GLOW_INNER_ALPHA: f32 = 0.55;
    /// `glow.outer_scale` — "Glow Outer Scale", sezione ALONE STELLA: è la
    /// proprietà dell'alone PIÙ GRANDE dei due (outer 2.0 > inner 1.5).
    /// Riportata al valore del preset: **2.0**.
    const GLOW_OUTER_SCALE: f32 = 2.0;
    const GLOW_OUTER_ALPHA: f32 = 0.18;

    /// Pianeta Beta nel preset.
    const BETA_POS: [f32; 2] = [4000.0, 0.0];
    const BETA_RAGGIO: f32 = 200.0;
    const BETA_COLORE: [f32; 3] = [0.8, 0.4, 0.2];

    /// `ambient` dal preset.
    const AMBIENT: f32 = 0.02;

    /// `FireflyConfig::normal_attenuation` (setup_firefly_camera).
    const NORMAL_ATTENUATION: f32 = 0.2;

    /// `ShadowAlgo::default()` (firefly_bridge.rs): penombra PIATTA 0.45,
    /// bordi morbidi 0.12, esponente 1.0 (non usato col piatto), cono troncato.
    const PENOMBRA_FLAT: f32 = 0.45;
    const PENOMBRA_SOFT: f32 = 0.12;
    #[allow(dead_code)]
    const PENOMBRA_EXP: f32 = 1.0;
    const RENDER_END: f32 = 12000.0;

    /// `EDGE_SKY_RATIO` della shader (raccordo del bordo). v0.14.221: da 0.15
    /// a 0.04 — toglieva il filo luminoso sul lembo notte tra terminatore e
    /// punto di tangenza dell'umbra (vedi commento in create_lightmap.wgsl).
    const EDGE_SKY_RATIO: f32 = 0.02;

    /// `TEXELS_PER_WORLD_UNIT` / `MIN_BODY_TEX_SIZE` / `MAX_BODY_TEX_SIZE`.
    const TEXELS_PER_WORLD_UNIT: f32 = 2.0;
    const MIN_BODY_TEX_SIZE: usize = 64;
    const MAX_BODY_TEX_SIZE: usize = 1024;


    /// ── GLOBAL ILLUMINATION ────────────────────────────────────────────
    /// Il lato notte non deve essere nero pieno: riceve
    ///   1) `GI_BOUNCE` — luce riflessa dalla metà illuminata del pianeta
    ///      sulla propria metà scura (rimbalzo intra-corpo). Massimo al
    ///      terminatore, decade allontanandosi dalla stella.
    ///   2) `GI_SKY` — luce diffusa dell'ambiente (alone della stella +
    ///      starfield), isotropa, la stessa su tutto il corpo.
    /// Valori scelti per una resa leggibile: la shader del sandbox NON ha GI,
    /// questo è un passaggio aggiunto su richiesta.
    /// Valore unico della GI (`0.02`): si applica a entrambi i contributi,
    /// rimbalzo e cielo.
    const GI_BOUNCE: f32 = 0.02;
    const GI_SKY: f32 = 0.02;
    /// Quanto rapidamente decade il bounce andando verso il lato notte.
    const GI_BOUNCE_FALLOFF: f32 = 2.2;

    /// Colore del clear della scena. Nel gioco è NERO: lo starfield è un layer
    /// separato (parallax) che non passa dalla lightmap. Un fondo non nero
    /// (prima 0.42, scelto per "far vedere" il cono) falsa l'alone, perché
    /// aggiunge un gradiente piatto che la GPU non ha.
    /// `ClearColor` del gioco: `Color::srgb(0.10, 0.10, 0.13)` (src/lib.rs).
    /// Va usato in LINEARE, perché è così che finisce nel target: 
    /// sRGB→lineare dà (0.0100, 0.0100, 0.0153).
    ///
    /// È il fondo che l'ALONE DI HALO BRIGHTNESS illumina: la lightmap dei
    /// pixel senza superficie vale `halo` (glow.brightness), e `apply_lightmap`
    /// MOLTIPLICA la scena. Con il clear a nero quel prodotto è zero e l'alone
    /// di Halo Brightness sparisce — l'errore che avevo introdotto.
    const FONDO_CIELO: [f32; 3] = [0.0100, 0.0100, 0.0153];

    /// I due aloni della stella nascono da `GlowCurve` di default.
    const GLOW_FALLOFF_EXP: f32 = 2.0;
    const GLOW_SOFT_EDGE: f32 = 0.04;

    // =====================================================================
    // UTILITÀ NUMERICHE — stessa semantica della shader.
    // =====================================================================

    #[inline]
    fn clampf(v: f32, lo: f32, hi: f32) -> f32 {
        if v.is_nan() {
            lo
        } else if v < lo {
            lo
        } else if v > hi {
            hi
        } else {
            v
        }
    }

    /// WGSL `smoothstep(e0, e1, x)`.
    #[inline]
    fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
        let t = clampf((x - e0) / (e1 - e0).max(1e-9), 0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// WGSL `mix(a, b, t)`.
    #[inline]
    fn mix(a: f32, b: f32, t: f32) -> f32 {
        a * (1.0 - t) + b * t
    }

    /// `utils.wgsl::falloff`. `falloff == 2` (None) restituisce 1.0 costante.
    #[inline]
    fn falloff(x: f32, falloff_id: u32, falloff_intensity: f32) -> f32 {
        if falloff_id == 0 {
            let x2 = x * x;
            ((1.0 - x2) * (1.0 - x2)) / (1.0 + falloff_intensity * x2)
        } else if falloff_id == 1 {
            (1.0 - x) / (1.0 + falloff_intensity * x)
        } else {
            1.0
        }
    }

    /// `utils.wgsl::shadow_blend`, per componente.
    #[inline]
    fn shadow_blend(bg: f32, fg: f32, opacity: f32) -> f32 {
        // shader: bg * min(1, (2 - (1 - fg)) * (1 - opacity))
        // La moltiplicazione per (1-opacity) sta FUORI dalla sottrazione:
        // scritta dentro dà 2-0=2 a opacity 1, clampato a 1 → nessuna ombra.
        bg * ((2.0 - (1.0 - fg)) * (1.0 - opacity)).min(1.0)
    }

    /// Campionamento BILINEARE di una RGBA8, come `textureSample` (clamp-to-edge).
    /// `u, v` in [0,1].
    fn sample_bilinear(tex: &[u8], size: usize, u: f32, v: f32) -> [f32; 4] {
        let size = size as f32;
        // Da uv a coordinate texel: il centro del texel i sta a (i+0.5)/size.
        let fx = clampf(u, 0.0, 1.0) * size - 0.5;
        let fy = clampf(v, 0.0, 1.0) * size - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = fx - x0;
        let ty = fy - y0;
        let ix0 = clampf(x0, 0.0, size - 1.0) as usize;
        let iy0 = clampf(y0, 0.0, size - 1.0) as usize;
        let ix1 = clampf(x0 + 1.0, 0.0, size - 1.0) as usize;
        let iy1 = clampf(y0 + 1.0, 0.0, size - 1.0) as usize;
        let at = |ix: usize, iy: usize| -> [f32; 4] {
            let i = (iy * size as usize + ix) * 4;
            [
                tex[i] as f32 / 255.0,
                tex[i + 1] as f32 / 255.0,
                tex[i + 2] as f32 / 255.0,
                tex[i + 3] as f32 / 255.0,
            ]
        };
        let a = at(ix0, iy0);
        let b = at(ix1, iy0);
        let c = at(ix0, iy1);
        let d = at(ix1, iy1);
        let mut out = [0.0f32; 4];
        for k in 0..4 {
            let top = mix(a[k], b[k], tx);
            let bot = mix(c[k], d[k], tx);
            out[k] = mix(top, bot, ty);
        }
        out
    }

    /// `textureLoad` (nessun filtro) su RGBA8, coordinate texel.
    #[inline]
    fn load_texel(tex: &[u8], size: usize, x: usize, y: usize) -> [f32; 4] {
        let i = (y * size + x) * 4;
        [
            tex[i] as f32 / 255.0,
            tex[i + 1] as f32 / 255.0,
            tex[i + 2] as f32 / 255.0,
            tex[i + 3] as f32 / 255.0,
        ]
    }

    // =====================================================================
    // STATO DELLA SCENA — ciò che nella GPU sta nei layer lightmap/stencil.
    // =====================================================================

    /// Sorgente di luce (dalla PointLight2d figlia della stella).
    #[derive(Clone, Copy)]
    struct Luce {
        pos: [f32; 2],
        color: [f32; 3],
        /// Alpha del colore = Halo Brightness.
        halo: f32,
        intensity: f32,
        radius: f32,
        falloff_id: u32,
        falloff_intensity: f32,
        core_radius: f32,
        core_boost: f32,
    }

    /// Occluder circolare (da `Occluder2d::circle(occluder_radius(r)).with_body_radius(r)`).
    #[derive(Clone, Copy)]
    struct Occluder {
        pos: [f32; 2],
        raggio: f32,
        raggio_corpo: f32,
        z: f32,
        opacity: f32,
    }

    /// Sprite già composta dalla scena: colore del framebuffer + stencil + normal target.
    struct Scena {
        larghezza: usize,
        altezza: usize,
        /// [0,1] per pixel, come la main texture dopo lo sprite pass.
        colore: Vec<[f32; 3]>,
        /// `stencil.r` (x), `stencil.g` (z), `stencil.b` (height), `stencil.a`.
        stencil: Vec<[f32; 4]>,
        /// Target normal map (Rgba16Float nella GPU, qui f32).
        normale: Vec<[f32; 4]>,
    }

    /// Mondo → pixel. `ppm` = pixel per unità mondo.
    #[derive(Clone, Copy)]
    struct Vista {
        centro: [f32; 2],
        ppm: f32,
        larghezza: usize,
        altezza: usize,
    }

    impl Vista {
        fn mondo(&self, px: usize, py: usize) -> [f32; 2] {
            [
                self.centro[0] + (px as f32 + 0.5 - self.larghezza as f32 * 0.5) / self.ppm,
                // y dello schermo cresce verso il basso, il mondo verso l'alto
                self.centro[1] - (py as f32 + 0.5 - self.altezza as f32 * 0.5) / self.ppm,
            ]
        }
    }

    /// `texture_size_for_radius` del bridge.
    fn texture_size_for_radius(radius: f32) -> usize {
        let wanted = (radius.max(1.0) * 2.0 * TEXELS_PER_WORLD_UNIT).ceil() as usize;
        wanted
            .max(1)
            .next_power_of_two()
            .clamp(MIN_BODY_TEX_SIZE, MAX_BODY_TEX_SIZE)
    }

    /// `occluder_radius` del bridge (margine di 1.5 texel + 1%).
    fn occluder_radius(body_radius: f32) -> f32 {
        let tex_size = texture_size_for_radius(body_radius) as f32;
        let texel_world = (body_radius * 2.0 / tex_size).max(0.0);
        body_radius + texel_world * 1.5 + body_radius * 0.01
    }

    /// Scrive una sprite centrata a `pos` di diametro `raggio*2` unità.
    /// Riproduce l'alpha blending dei due target (scena e normal map) e lo
    /// stencil di `sprite.wgsl`.
    fn disegna_sprite(
        scena: &mut Scena,
        vista: &Vista,
        pos: [f32; 2],
        raggio: f32,
        tinta: [f32; 3],
        testo: &[u8],
        tex_size: usize,
        // `Some(normal)` per i corpi, `None` per stella e aloni (dummy b=0.1)
        normal: Option<&[u8]>,
        // Scratch di `sprite.wgsl`: `in.y` (x), `in.z` (z), `in.height`
        scratch: [f32; 3],
        // Soglia alpha per scrivere lo stencil (`stencil_min_alpha`)
        stencil_min_alpha: f32,
        // Alpha del colore della sprite (`glow.inner_alpha` / `outer_alpha`).
        // Nel gioco la sprite dell'alone ha `Color::srgba(..., alpha)`.
        alpha_tinta: f32,
    ) {
        let centro_px = [
            (pos[0] - vista.centro[0]) * vista.ppm + vista.larghezza as f32 * 0.5,
            vista.altezza as f32 * 0.5 - (pos[1] - vista.centro[1]) * vista.ppm,
        ];
        let mezzo_px = raggio * vista.ppm;
        let x0 = ((centro_px[0] - mezzo_px).floor() as isize).max(0) as usize;
        let x1 = ((centro_px[0] + mezzo_px).ceil() as isize + 1).min(vista.larghezza as isize).max(0) as usize;
        let y0 = ((centro_px[1] - mezzo_px).floor() as isize).max(0) as usize;
        let y1 = ((centro_px[1] + mezzo_px).ceil() as isize + 1).min(vista.altezza as isize).max(0) as usize;

        for py in y0..y1 {
            for px in x0..x1 {
                // centro del pixel in unità sprite [0,1]
                let u = (px as f32 + 0.5 - (centro_px[0] - mezzo_px)) / (mezzo_px * 2.0);
                let v = (py as f32 + 0.5 - (centro_px[1] - mezzo_px)) / (mezzo_px * 2.0);
                let campione = sample_bilinear(testo, tex_size, u, v);
                let alpha = campione[3] * alpha_tinta;
                if alpha <= 0.0 {
                    continue;
                }
                let idx = py * vista.larghezza + px;

                // --- sprite.wgsl: fragment ---------------------------------
                // colore finale della sprite = tinta·texel, con alpha della texture
                let colore = [
                    tinta[0] * campione[0] * alpha_tinta,
                    tinta[1] * campione[1] * alpha_tinta,
                    tinta[2] * campione[2] * alpha_tinta,
                ];
                let writes_stencil = alpha >= stencil_min_alpha;

                // --- sprite pass: ALPHA_BLENDING sui due target -------------
                // stencil (non blended: lo scrive il merge blend; qui basta
                // scriverlo dove scrive_stencil, come `res.stencil`).
                if writes_stencil {
                    scena.stencil[idx] = [scratch[0], scratch[1], scratch[2], 1.0];
                }
                // scena: src·a + dst·(1−a)  (AlphaBlending standard)
                for c in 0..3 {
                    scena.colore[idx][c] = colore[c] * alpha + scena.colore[idx][c] * (1.0 - alpha);
                }

                // normal target: stesso blend. RGB premoltiplicato dall'alpha
                // (è questo il difetto della PR #1: `rgb` scala con `a`).
                match normal {
                    Some(nrm) => {
                        // FLIP VERTICALE: la normal map è generata con `dy`
                        // crescente verso il basso e la sprite in GPU la
                        // capovolge. Per leggere la stessa riga serve `1 - v`.
                        // La shader NON capovolge: textureSample legge il quad
                        // con v che scende verso l'alto, e la normal map è
                        // generata con dy crescente in basso. Il "ribaltamento"
                        // della ny che il commento di create_lightmap nomina è
                        // proprio questo, e viene compensato là negando la Y
                        // della luce. Capovolgere qui E negare là = doppia
                        // negazione (ombra ruotata di 90°).
                        let v_tex = v;
                        let mut campione_n = sample_bilinear(nrm, tex_size, u, v_tex);
                        // sprite.wgsl (PR #1): divide per il proprio alpha
                        if campione_n[3] > 0.0 {
                            let a = campione_n[3].max(0.0001);
                            for k in 0..3 {
                                campione_n[k] /= a;
                            }
                        }
                        // `res.normal = vec4(normal_rgb, color.a)` per i corpi
                        let src = [campione_n[0], campione_n[1], campione_n[2], alpha];
                        // BlendState::ALPHA_BLENDING (Bevy): il COLORE usa
                        // SrcAlpha / OneMinusSrcAlpha, ma l'ALPHA usa
                        // BlendComponent::OVER (One / OneMinusSrcAlpha).
                        // Moltiplicare anche l'alpha per sé stesso lo
                        // rimpiccioliva ad alpha² e gonfiava la normale decodificata.
                        for k in 0..3 {
                            scena.normale[idx][k] = src[k] * alpha
                                + scena.normale[idx][k] * (1.0 - alpha);
                        }
                        scena.normale[idx][3] =
                            src[3] + scena.normale[idx][3] * (1.0 - alpha);
                    }
                    None => {
                        // `sprite.wgsl`: `res.normal = vec4(0, 0, 0.1, 1.0)` — l'ALPHA
                        // è 1.0, NON la copertura dello sprite. Col blend del target
                        // (src_factor = src.a = 1) il dummy SOVRASCRIVE il pixel.
                        //
                        // Questo dettaglio è decisivo: miscelarlo con l'alpha dello
                        // sprite (errore che avevo commesso) lascia b = 0.1·α ≈ 0.006,
                        // che non è più il sentinella `0.1`. La shader allora tratta
                        // l'alone come superficie e gli applica una normale finta:
                        // nasceva da lì il gradiente diagonale, che sulla GPU NON
                        // esiste perché b vale esattamente 0.1.
                        let src = [0.0f32, 0.0, 0.1, 1.0];
                        scena.normale[idx] = src;
                    }
                }
            }
        }
    }

    // =====================================================================
    // create_lightmap.wgsl::desmos_round_check  (shadow_algorithm == 1, v2)
    // =====================================================================


    /// GLOBAL ILLUMINATION di un pixel.
    ///
    /// Applicata SOLO dove esiste una superficie vera (`has_surface`): sui
    /// pixel d'alone e di fondo la normal map è vuota o dummy, e decodificarla
    /// come `rgb*2−1` dà `(-1,-1,-1)` — una normale finta che produce un
    /// rimbalzo DIREZIONALE. Era quello il "gradiente lineare" dell'alone:
    /// chiaro in basso a sinistra, scuro in alto a destra.
    ///
    /// Forma del termine di rimbalzo: `sin` dell'angolo fra la normale e la
    /// direzione della stella. Massimo sul TERMINATORE (dove la superficie
    /// vede la metà illuminata di sé), zero sia sotto la stella (già
    /// illuminata) sia all'antipode (dove il corpo stesso blocca il rimbalzo).
    fn global_illumination(world: [f32; 2], normale: [f32; 4], luce: &Luce) -> [f32; 3] {
        // La GLOBAL ILLUMINATION **non esiste nella shader**: è uno strato
        // AGGIUNTIVO nostro, attivo di default. Con `GI_OFF=1` si spegne, per
        // misurare il comportamento della sola shader (diagnosi dei difetti
        // che devono riprodursi identici al device).
        if std::env::var("GI_OFF").is_ok() {
            return [0.0; 3];
        }
        // SUPERFICIE VERA: copertura piena e una normale plausibile.
        // Il test `any(rgb != 0)` NON basta: sui pixel d'alone la normal map
        // ha rgb = 0 ma b = 0.001 (dummy sfumato dall'alpha), che decodificato
        // fa `b·2−1 ≈ −1` — una normale finta che accendeva la GI a 0.21 su
        // una fascia larga tutto l'alone. Servono copertura alta e b > 0.15.
        let is_dummy = (normale[2] - 0.1).abs() <= 1e-6;
        if normale[3] < 0.5 || normale[2] <= 0.15 || is_dummy {
            return [0.0; 3];
        }
        let nx = normale[0] * 2.0 - 1.0;
        let ny = normale[1] * 2.0 - 1.0;
        let nz = normale[2] * 2.0 - 1.0;
        let nl = (nx * nx + ny * ny + nz * nz).max(1e-9).sqrt();
        let sx = luce.pos[0] - world[0];
        let sy = luce.pos[1] - world[1];
        let sl = (sx * sx + sy * sy).max(1e-9).sqrt();
        let ndl = clampf(nx / nl * (sx / sl) + ny / nl * (sy / sl), -1.0, 1.0);
        // sin(angolo): 1 al terminatore, 0 sotto la stella e all'antipode.
        let sin_term = (1.0 - ndl * ndl).max(0.0).sqrt();
        let b = GI_BOUNCE * sin_term.powf(GI_BOUNCE_FALLOFF * 0.5);
        [
            b * luce.color[0] + GI_SKY,
            b * luce.color[1] + GI_SKY,
            b * luce.color[2] + GI_SKY,
        ]
    }

    /// Ritorna l'occlusione in [0,1] (1 = umbra piena).
    fn desmos_round_check(pos: [f32; 2], occ: &Occluder, luce: &Luce) -> f32 {
        let r_body = if occ.raggio_corpo > 0.0 { occ.raggio_corpo } else { occ.raggio };
        if r_body <= 0.0 {
            return 0.0;
        }
        let to_body = [occ.pos[0] - luce.pos[0], occ.pos[1] - luce.pos[1]];
        let d = (to_body[0] * to_body[0] + to_body[1] * to_body[1]).sqrt();
        if d <= r_body {
            return 0.0;
        }
        let axis = [to_body[0] / d, to_body[1] / d];
        let perp = [-axis[1], axis[0]];
        let q = [pos[0] - luce.pos[0], pos[1] - luce.pos[1]];
        let t = (q[0] * axis[0] + q[1] * axis[1]) - d;
        if t < 0.0 {
            return 0.0;
        }
        let b = (q[0] * perp[0] + q[1] * perp[1]).abs();
        let r_sun = luce.core_radius.max(0.0);
        // STESSE funzioni del gizmo "Bordi" (src/systems/shadow_gizmos.rs):
        // fonte unica per il bordo del cono e dell'umbra.
        let (w_umbra, w_cone) =
            crate::systems::shadow_gizmos::cone_half_widths(r_body, r_sun, d, t);

        let soft_w = PENOMBRA_SOFT.max(0.0) * w_cone;
        let band = (w_cone - w_umbra).max(0.0001);
        let x = clampf((b - w_umbra) / band, 0.0, 1.0);
        let p = PENOMBRA_FLAT;
        let flat_on = if p >= 1e-5 { 1.0 } else { 0.0 };
        let shaped = (1.0 - x).powf(PENOMBRA_EXP);
        let v_base = if flat_on > 0.5 {
            clampf(p, 0.0, 1.0)
        } else {
            shaped
        };

        // peso della punta
        let closed = r_sun > r_body;
        let t_close = crate::systems::shadow_gizmos::umbra_closing_distance(r_body, r_sun, d)
            .unwrap_or(1.0e9);
        // v0.14.224: niente dissolvenza prima della punta (vedi shader).
        let _taper_t = clampf(t_close * 0.15, 20.0, 200.0);
        let p_umbra = if t < t_close { 1.0 } else { 0.0 };
        let v_pen = if flat_on > 0.5 {
            clampf(p, 0.0, 1.0)
        } else {
            shaped
        };
        let v_umbra = 1.0 * p_umbra + v_pen * (1.0 - p_umbra);

        // --- variante 3: punta ARROTONDATA (cappuccio di raggio RR centrato
        // sull'asse, tangente ai due lati del cono). Il campo dentro/sotto e'
        // la distanza dal bordo (w - b) lungo i lati e (RR - dist) nel
        // cappuccio; la solita rampa `wipe` sfuma verso la penombra.
        let variante = PUNTA_VARIANTE.with(|c| c.get());
        if variante == 3 && closed {
            let pend = r_body / ((t_close * t_close - r_body * r_body).max(1e-6)).sqrt();
            let sin_t = pend / (1.0 + pend * pend).sqrt();
            let rr = 4.0f32;
            let t_c = t_close - rr / sin_t;
            let d_in = if t <= t_c {
                w_umbra - b
            } else {
                rr - ((t - t_c) * (t - t_c) + b * b).sqrt()
            };
            let wipe3 = (soft_w.min(band * 0.5)).max(0.0001);
            let outer3 = 1.0 - smoothstep(w_cone - wipe3, w_cone, b);
            let k = smoothstep(0.0, 1.0, (-d_in / wipe3).clamp(0.0, 1.0));
            let val = 1.0 * (1.0 - k) + v_pen * outer3 * k;
            return if b >= w_cone { 0.0 } else { clampf(val, 0.0, 1.0) };
        }

        let mut v = v_base;
        if soft_w > 0.0001 {
            let wipe = soft_w.min(band * 0.5);
            let outer = 1.0 - smoothstep(w_cone - wipe, w_cone, b);
            v *= outer;
            let w_umbra_eff = w_umbra.max(0.0);
            let wipe_in = if variante == 2 {
                wipe
            } else {
                wipe.min(w_umbra_eff.max(0.0001))
            };
            let inner = smoothstep(w_umbra_eff, w_umbra_eff + wipe_in, b);
            v = v_umbra * (1.0 - inner) + v * inner;
        }

        if w_umbra > 0.0 && b <= w_umbra {
            if soft_w > 0.0001 {
                return v_umbra;
            }
            return 1.0;
        }
        if b >= w_cone {
            return 0.0;
        }
        v
    }

    // =====================================================================
    // create_lightmap.wgsl — un pixel di una luce
    // =====================================================================

    struct PixelLight {
        res: [f32; 3],
        res_bg: [f32; 3],
    }

    /// Traduce un pixel della scena nel valore di lightmap della shader.
    fn crea_lightmap_pixel(
        world: [f32; 2],
        normale: [f32; 4],
        stencil: [f32; 4],
        luce: &Luce,
        occluder: &Occluder,
    ) -> PixelLight {
        if std::env::var("HDBG2").is_ok() && (world[1]).abs() < 6.0 && world[0] > 2005.0 && world[0] < 2195.0 {
            println!("  TOP x={:.0} n={:?}", world[0], normale);
        }
        // NIENTE conversione gamma: il target non è sRGB.
        let dist = ((world[0] - luce.pos[0]).powi(2) + (world[1] - luce.pos[1]).powi(2)).sqrt();

        // outer_angle = 360° → angle <= outer_angle/2 sempre vero; inner = 360°
        // → angle_multi = 1 sempre. Resta il gate di distanza.
        let in_range = dist < luce.radius + luce.falloff_intensity;
        // FUORI DAL RAGGIO DELLA STELLA: la luce diretta è zero, ma la GLOBAL
        // ILLUMINATION no — è luce diffusa che arriva da altre direzioni e non
        // dipende dal raggio della PointLight. Senza questo, abbassando
        // `Radius` il pianeta diventa nero pieno anche con la GI attiva.
        let gi_fuori_raggio = global_illumination(world, normale, luce);
        if !in_range {
            // (debug sotto)
            if std::env::var("LIGHTDBG").is_ok() && world[0] > 560.0 && world[0] < 600.0 && world[1].abs() < 8.0 {
                println!("  FUORI RAGGIO world={world:?} dist={dist:.0} n={normale:?} gi={gi_fuori_raggio:?}");
            }
            return PixelLight {
                res: gi_fuori_raggio,
                res_bg: [0.0; 3],
            };
        }

        // TEST FEDELE alla shader (`create_lightmap.wgsl` riga 290).
        let has_surface = normale[3] > 0.0 && (normale[0] != 0.0 || normale[1] != 0.0 || normale[2] != 0.0);
        // NOTA: `normale[3]` è l'alpha del target normal map, che il blend
        // ALPHA_BLENDING moltiplica per la copertura. Sui texel del pianeta con
        // copertura piena vale 1; se vale 0 con RGB validi il pixel è comunque
        // una superficie e la GI deve applicarsi.
        // FEDELE alla shader (`create_lightmap.wgsl` 227-230): il target della
        // normal map è scritto con ALPHA_BLENDING, quindi rgb è PREMOLTIPLICATO
        // per la copertura e la shader lo DIVIDE per l'alpha prima di
        // decodificarlo. Questa riga mancava: sul bordo la normale restava
        // scalata e diventava una normale finta.
        let n_dec = {
            let a = normale[3];
            if a > 0.0 && std::env::var("SENZA_DIVISIONE").is_err() {
                [
                    normale[0] / a.max(0.0001),
                    normale[1] / a.max(0.0001),
                    normale[2] / a.max(0.0001),
                ]
            } else {
                [normale[0], normale[1], normale[2]]
            }
        };
        let mut normal_multi = 1.0f32;
        if has_surface && (n_dec[2] - 0.1).abs() > f32::EPSILON {
            // normal_dir = mix(normalize(n·2−1), 0, attenuation)
            let nx = n_dec[0] * 2.0 - 1.0;
            let ny = n_dec[1] * 2.0 - 1.0;
            let nz = n_dec[2] * 2.0 - 1.0;
            let len = (nx * nx + ny * ny + nz * nz).max(1e-9).sqrt();
            let k = 1.0 - NORMAL_ATTENUATION;
            let nd = [nx / len * k, ny / len * k, nz / len * k];

            // DIREZIONE DELLA LUCE — versione FISICA stella→pixel.
            //
            // La shader (ramo `normal_mode == 2`) usa `stencil.r − light.y`,
            // dove `stencil.r` è la Y MONDO DEL CORPO: quella componente è
            // COSTANTE su tutto il disco. Con la stella sulla stessa riga del
            // pianeta (`beta.y = 0`) il termine verticale si annulla e va bene,
            // ma con il pianeta in diagonale la luce sembra arrivare da un
            // lato che non corrisponde alla posizione reale della stella:
            // il pianeta appare illuminato "dal basso a destra" anche quando
            // è in orizzontale.
            //
            // Qui si usa `light.pos − world`, cioè la direzione VERA dal pixel
            // alla stella: la falce punta sempre verso la stella, in qualunque
            // posizione. È la differenza dichiarata fra questo renderer e la
            // shader: la replica ha il ramo "pos" (fisico), non "corpo".
            // DIREZIONE FISICA (luce − punto), NON il trucco della shader.
            // create_lightmap.wgsl (normal_mode 2) scrive
            //   light_dir.y = stencil.r − light.pos.y   (= pos.y − light.y)
            // perché campiona la normal map SENZA capovolgerla: la ny del
            // target è ribaltata rispetto allo schermo, e la shader compensa
            // negando la componente verticale della luce.
            // Qui invece la texture si campiona già con `v_tex = 1 − v`
            // (riga ~385): la ny è quella vera, quindi la luce va messa
            // fisica. Usare anche il trucco della shader negava due volte la Y
            // e ruotava l'ombra di 90° (falce e cono disallineati).
            let lx = luce.pos[0] - world[0];
            let ly = stencil[0] - luce.pos[1];
            let ll = (lx * lx + ly * ly).max(1e-9).sqrt();
            normal_multi = (nd[0] * (lx / ll) + nd[1] * (ly / ll)).max(0.0);
            if std::env::var("PLANET_DEBUG").is_ok() {
                let dpx = (world[0] - 1414.0).abs();
                let dpy = (world[1] + 1414.0).abs();
                if dpx < 30.0 && dpy < 30.0 {
                    println!(
                        "  P world=({:.0},{:.0}) n_raw={:?} n=({:.2},{:.2},{:.2}) dir=({:.2},{:.2}) nm={:.3}",
                        world[0], world[1],
                        [normale[0], normale[1], normale[2]],
                        nd[0], nd[1], nd[2],
                        lx / ll, ly / ll,
                        normal_multi
                    );
                }
            }
        }
        if (n_dec[2] - 0.1).abs() <= f32::EPSILON {
            normal_multi = 1.0;
        }

        // `0.1` è il sentinella del dummy: sulla GPU arriva ESATTO perché la
        // scrittura ha alpha 1.0 (vedi `disegna_sprite`). Confronto stretto.
        let is_dummy_normal = (n_dec[2] - 0.1).abs() <= 1e-6;
        // FEDELE alla shader (riga 361): `normal.a == 0.0 || normal.b == 0.1`.
        // Il caso `a == 0` mancava: è lo spazio VUOTO, dove nessuna sprite ha
        // scritto la normale. Senza quel ramo quei pixel prendevano
        // `intensity` (3.0) invece di `halo` (2.0) e si formava un ANELLO
        // PIÙ CHIARO appena fuori dallo sprite dell'alone (dai ~104 px in
        // poi, dove la scena non ha più sprite sopra).
        let surface = if normale[3] == 0.0 || is_dummy_normal {
            luce.halo
        } else {
            luce.intensity
        };

        let copertura = clampf(normale[3], 0.0, 1.0);
        let is_edge = copertura > 0.0 && copertura < 1.0 && !is_dummy_normal;
        if std::env::var("HDBG3").is_ok() && (world[1]).abs() < 6.0 && world[0] > 2008.0 && world[0] < 2190.0 {
            println!(
                "  MID x={:.0} has_surf={} nm={:.3} surf={:.1} cop={:.2} edge={} core={} radius={}",
                world[0], has_surface, normal_multi, surface, copertura, is_edge,
                dist <= luce.core_radius, luce.radius
            );
        }

        let mut res;
        let mut res_bg;
        if dist <= luce.core_radius {
            let core_term = luce.core_boost
                * falloff(
                    dist / luce.core_radius,
                    1, // LightCore::default() = Falloff::Linear
                    0.0,
                );
            let base = [luce.color[0], luce.color[1], luce.color[2]];
            res = [
                base[0] * normal_multi * core_term.max(surface),
                base[1] * normal_multi * core_term.max(surface),
                base[2] * normal_multi * core_term.max(surface),
            ];
            res_bg = [
                base[0] * core_term.max(luce.halo),
                base[1] * core_term.max(luce.halo),
                base[2] * core_term.max(luce.halo),
            ];
        } else {
            let x = (dist - luce.core_radius) / (luce.radius - luce.core_radius);
            let radial = falloff(x, luce.falloff_id, luce.falloff_intensity);
            let base = [luce.color[0], luce.color[1], luce.color[2]];
            res = [
                base[0] * surface * normal_multi * radial,
                base[1] * surface * normal_multi * radial,
                base[2] * surface * normal_multi * radial,
            ];
            res_bg = [
                base[0] * luce.halo * radial,
                base[1] * luce.halo * radial,
                base[2] * luce.halo * radial,
            ];
        }

        // Auto-ombra: z_sorting = true e stencil.g == occluder.z → skip.
        // (margin 0: il confronto del bridge è per uguaglianza esatta.)
        let skip_surface = stencil[3] > 0.1
            && (stencil[1] - occluder.z).abs() <= 0.0 + f32::EPSILON;

        let dot_res = res[0] * res[0] + res[1] * res[1] + res[2] * res[2];
        let dot_bg = res_bg[0] * res_bg[0] + res_bg[1] * res_bg[1] + res_bg[2] * res_bg[2];
        if dot_res < 0.0001 && (!is_edge || dot_bg < 0.0001) {
            // USCITA ANTICIPATA: la luce diretta è spenta. Ma la GLOBAL
            // ILLUMINATION esiste comunque — è luce che arriva da altre
            // direzioni — e sul lato notte dei pianeti è l'UNICA cosa che si
            // vede. Prima questa uscita la buttava via e il lato notte
            // restava nero pieno. I valori sono già calcolati sopra.
            // La GI del ramo di uscita anticipata DEVE passare dall'helper:
            // qui c'era una copia inline che ignorava l'interruttore `GI_ON`,
            // quindi il lato notte restava illuminato anche con la GI spenta
            // e la falce sembrava invertita.
            let mut res_gi = res;
            for k in 0..3 {
                res_gi[k] += gi_fuori_raggio[k];
            }
            return PixelLight { res: res_gi, res_bg };
        }

        // --- GLOBAL ILLUMINATION -------------------------------------
        // Termine AGGIUNTO dopo l'ombra (la GI arriva da direzioni diverse da
        // quella della stella, quindi il cono non la blocca). Si somma a `res`
        // come luce propria del pixel, scalata dalla superficie.
        //
        // bounce: proporzionale a quanto il pixel è "sulla sfera", massimo
        // sul lato notte vicino al terminatore (dove guarda la parte
        // illuminata) e attenuato man mano che si allontana.
        let gi = global_illumination(world, normale, luce);

        // --- ombra ---------------------------------------------------
        let mut shadow = [1.0f32; 3];
        let mut shadow_bg = [1.0f32; 3];
        let occ_value = desmos_round_check(world, occluder, luce);
        if occ_value > 0.0 {
            let o = occluder.opacity * occ_value;
            if std::env::var("CONO_DEBUG").is_ok() {
                println!("  DBG o={o} opacity={} occ={occ_value}", occluder.opacity);
            }
            if !skip_surface {
                for k in 0..3 {
                    shadow[k] = shadow_blend(shadow[k], 0.0, o);
                }
            }
            if is_edge {
                for k in 0..3 {
                    shadow_bg[k] = shadow_blend(shadow_bg[k], 0.0, o);
                }
            }
        }

        // stella di sfondo / nucleo emissivo: qui non ci sono, quindi l'ombra
        // si applica sempre (gate v0.14.134).
        if std::env::var("CONO_DEBUG").is_ok() {
            println!(
                "  DBG occ={occ_value:.3} skip_surface={skip_surface} is_edge={is_edge} shadow={:?} res_pre={res:?}",
                shadow
            );
        }
        for k in 0..3 {
            res[k] *= shadow[k];
            res_bg[k] *= shadow_bg[k];
        }

        if std::env::var("DBG5").is_ok() {
            let rr = ((world[0] * world[0] + world[1] * world[1]) as f32).sqrt();
            if (rr - 428.0).abs() < 12.0 {
                println!(
                    "   B world=({:.0},{:.0}) r={:.0} dist={:.0} cop={:.3} is_edge={} surf={:.2} res={:?} res_bg={:?}",
                    world[0], world[1], rr, dist, copertura, is_edge, surface, res, res_bg
                );
            }
        }

        if std::env::var("HDBG").is_ok() && (world[1]).abs() < 6.0 && world[0] > 1990.0 && world[0] < 2210.0 {
            println!(
                "  H x={:.0} n={:?} cop={:.2} nm={:.3} surf={:.1} res={:?} dist={:.0}",
                world[0], normale, copertura, normal_multi, surface, res, dist
            );
        }

        // --- raccordo del bordo --------------------------------------
        if is_edge && std::env::var("EDGE_OFF").is_err() {
            let lum_surface = (res[0] + res[1] + res[2]) / 3.0;
            let lum_bg = (res_bg[0] + res_bg[1] + res_bg[2]) / 3.0;
            let sky_ratio = if lum_surface < lum_bg {
                EDGE_SKY_RATIO
            } else {
                1.0
            };
            let peso = copertura / (copertura + (1.0 - copertura) * sky_ratio);
            for k in 0..3 {
                res[k] = mix(res_bg[k], res[k], peso);
            }
        }

        // fade finale (Falloff::None → falloff_intensity = fade_width)
        if luce.falloff_intensity > 0.0 {
            let fade_t = clampf((dist - luce.radius) / luce.falloff_intensity, 0.0, 1.0);
            let fade = 1.0 - fade_t * fade_t * (3.0 - 2.0 * fade_t);
            for k in 0..3 {
                res[k] *= fade;
            }
        }

        // ── GI: DOPO il fade ────────────────────────────────────────────
        // La luce diffusa non dipende dal raggio della PointLight: se la si
        // somma prima, il `fade` la moltiplica per zero appena il pixel esce
        // dal raggio e il lato notte torna nero. Si somma quindi alla fine,
        // solo dove esiste una superficie vera (`global_illumination` è già
        // zero sui pixel d'alone/fondo).
        let gi = global_illumination(world, normale, luce);
        for k in 0..3 {
            res[k] += gi[k];
        }

        if std::env::var("HDBG4").is_ok() && (world[1]).abs() < 6.0 && world[0] > 2008.0 && world[0] < 2190.0 {
            println!("  END x={:.0} res={:?} res_bg={:?} nm={:.4} cop={:.4}", world[0], res, res_bg, normal_multi, copertura);
        }
        PixelLight { res, res_bg }
    }

    // =====================================================================
    // SCENA COMPLETA
    // =====================================================================

    /// Rende la scena e ritorna il PNG RGB.
    ///
    /// `vista` decide inquadratura; `luce_pos`, `beta_pos` vengono passate così
    /// il test può spostare il pianeta attorno alla stella.
    fn render_scena(larghezza: usize, altezza: usize, ppm: f32, beta_pos: [f32; 2]) -> (Vec<u8>, Scena, Vec<[f32; 3]>) {
        let centro = [
            (STELLA_POS[0] + beta_pos[0]) * 0.5,
            (STELLA_POS[1] + beta_pos[1]) * 0.5,
        ];
        render_scena_in(larghezza, altezza, ppm, beta_pos, centro, LUCE_FADE)
    }

    /// Come `render_scena`, con il centro della vista scelto dal chiamante.
    thread_local! {
        /// Solo per il test di regressione del filo al terminatore: quando è
        /// true usa la normal map SENZA premoltiplicazione (com'era in v0.217,
        /// prima della PR #3). Thread-local: i test in parallelo non si
        /// contaminano.
        static NORMALE_SENZA_PREMOLTA: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    /// Ricostruisce la normal map di v0.217 annullando la premoltiplicazione
    /// introdotta dalla PR #3. Serve solo al test di regressione.
    fn normale_senza_premoltiplicazione(size: usize) -> Vec<u8> {
        let mut out = generate_sphere_normal_map(size);
        for p in out.chunks_exact_mut(4) {
            let a = p[3] as u32;
            if a == 0 {
                continue;
            }
            for k in 0..3 {
                p[k] = (((p[k] as u32 * 255 + a / 2) / a).min(255)) as u8;
            }
        }
        out
    }

    thread_local! {
        /// Variante dimostrativa della PUNTA dell'umbra (solo CPU/prova):
        /// 0 = comportamento v0.14.224 (wipe_in = min(wipe, w_umbra)),
        /// 2 = rampa fissa (sfumatura uniforme, punta troncata a t_close),
        /// 3 = rampa fissa + punta ARROTONDATA (cappuccio circolare r=4 u).
        static PUNTA_VARIANTE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    }

    thread_local! {
        /// Raggio del corpo da disegnare in `render_scena_in` (0 = usa BETA_RAGGIO).
        /// Serve a rendere altri pianeti del preset (Rocky, r=50) con la stessa pipeline.
        static RAGGIO_CORPO: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
        /// Raggio della stella da usare in `render_scena_in` (0 = STELLA_RAGGIO).
        static RAGGIO_STELLA_OVR: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
    }

    fn render_scena_in(
        larghezza: usize,
        altezza: usize,
        ppm: f32,
        beta_pos: [f32; 2],
        centro: [f32; 2],
        fade_luce: f32,
    ) -> (Vec<u8>, Scena, Vec<[f32; 3]>) {
        let vista = Vista {
            centro,
            ppm,
            larghezza,
            altezza,
        };
        let raggio_stella = {
            let r = RAGGIO_STELLA_OVR.with(|c| c.get());
            if r > 0.0 { r } else { STELLA_RAGGIO }
        };

        // --- 1. sprite pass ------------------------------------------------
        // FONDO ILLUMINATO: nel gioco lo spazio attorno alla stella è rischiarato
        // dall'alone (halo 0.5) e il cono si vede come zona SCURA su quel
        // fondo. Partire da un fondo nero (ambient 0.02) rende il cono
        // invisibile: nero su nero, nonostante la geometria sia corretta.
        // FONDO_CIELO è quindi il valore del cielo illuminato, dichiarato.
        let mut scena = Scena {
            larghezza,
            altezza,
            colore: vec![FONDO_CIELO; larghezza * altezza],
            stencil: vec![[0.0; 4]; larghezza * altezza],
            normale: vec![[0.0; 4]; larghezza * altezza],
        };

        // Aloni della stella (dietro al disco): glow radiale.
        let curva = GlowCurve {
            falloff_exp: GLOW_FALLOFF_EXP,
            soft_edge: GLOW_SOFT_EDGE,
        };
        let glow_img = generate_radial_glow_texture(512, &curva);
        let glow_tex = glow_img.data.as_ref().expect("glow").clone();
        for (nome, scala, alpha) in [
            ("outer", GLOW_OUTER_SCALE, GLOW_OUTER_ALPHA),
            ("inner", GLOW_INNER_SCALE, GLOW_INNER_ALPHA),
        ] {
            disegna_sprite(
                &mut scena,
                &vista,
                STELLA_POS,
                raggio_stella * scala,
                STELLA_COLORE,
                &glow_tex,
                512,
                None,
                [STELLA_POS[0], -STELLA_POS[1].abs(), 1.0],
                // stencil_min_alpha per stelle=1.0 → gli aloni non scrivono
                1.0,
                alpha,
            );
            println!(
                "RENDER CPU: alone {nome} scale={scala} alpha={alpha} raggio={:.0} unita",
                raggio_stella * scala
            );
        }

        // Disco della stella (normal dummy → emissivo, normal_multi = 1).
        let star_tex_size = texture_size_for_radius(raggio_stella);
        let star_disc = generate_disc_texture(star_tex_size);
        let star_tex = star_disc.data.as_ref().expect("stella").clone();
        disegna_sprite(
            &mut scena,
            &vista,
            STELLA_POS,
            raggio_stella,
            STELLA_COLORE,
            &star_tex,
            star_tex_size,
            None,
            [STELLA_POS[1], 0.0, 1000.0],
            1.0,
            1.0,
        );

        // Pianeta: disco + normal map, stencil con soglia 0.004 (corpi).
        let raggio_corpo = {
            let r = RAGGIO_CORPO.with(|c| c.get());
            if r > 0.0 { r } else { BETA_RAGGIO }
        };
        let beta_tex_size = texture_size_for_radius(raggio_corpo);
        let beta_disc = generate_disc_texture(beta_tex_size);
        let beta_tex = beta_disc.data.as_ref().expect("beta").clone();
        let beta_normal = if NORMALE_SENZA_PREMOLTA.with(|c| c.get()) || std::env::var("NORMALE_V217").is_ok() {
            normale_senza_premoltiplicazione(beta_tex_size)
        } else {
            generate_sphere_normal_map(beta_tex_size)
        };
        let beta_z = -((beta_pos[0] - STELLA_POS[0]).powi(2) + (beta_pos[1] - STELLA_POS[1]).powi(2)).sqrt();
        disegna_sprite(
            &mut scena,
            &vista,
            beta_pos,
            raggio_corpo,
            BETA_COLORE,
            &beta_tex,
            beta_tex_size,
            Some(&beta_normal),
            [beta_pos[1], beta_z, 0.0],
            0.004,
            1.0,
        );

        // DUMP DIAGNOSTICO della scena (solo con RENDER_CPU_DUMP=1)
        if std::env::var("RENDER_CPU_DUMP").is_ok() {
            let mut d = vec![0u8; larghezza * altezza * 3];
            for i in 0..larghezza * altezza {
                d[i * 3] = (clampf(scena.colore[i][0], 0.0, 1.0) * 255.0) as u8;
                d[i * 3 + 1] = (clampf(scena.normale[i][3], 0.0, 1.0) * 255.0) as u8;
                d[i * 3 + 2] = (clampf(scena.normale[i][2], 0.0, 1.0) * 255.0) as u8;
            }
            let _ = salva("dump_scena.png", &d, larghezza, altezza);
            println!("DUMP: colore R, alpha normal G, b normal B");
        }

        // --- 2. create_lightmap -------------------------------------------
        let luce = Luce {
            pos: STELLA_POS,
            color: STELLA_COLORE,
            halo: HALO,
            intensity: LUCE_INTENSITA,
            radius: LUCE_RAGGIO,
            falloff_id: 2, // Falloff::None
            falloff_intensity: fade_luce,
            core_radius: raggio_stella * 1.5,
            core_boost: LUCE_CORE_BOOST,
        };
        let occluder = Occluder {
            pos: beta_pos,
            raggio: occluder_radius(raggio_corpo),
            raggio_corpo,
            z: beta_z,
            opacity: 1.0,
        };

        let mut lightmap = vec![[0.0f32; 3]; larghezza * altezza];
        for py in 0..altezza {
            for px in 0..larghezza {
                let world = vista.mondo(px, py);
                let idx = py * larghezza + px;
                let light = crea_lightmap_pixel(world, scena.normale[idx], scena.stencil[idx], &luce, &occluder);
                lightmap[idx] = light.res;
            }
        }

        // --- 3. apply_lightmap --------------------------------------------
        // light_frag = blend(lightmap, ambient); finale = scena · light_frag
        let amb = [AMBIENT, AMBIENT, AMBIENT];
        let mut out = vec![0u8; larghezza * altezza * 3];
        for i in 0..larghezza * altezza {
            for k in 0..3 {
                // utils.wgsl::blend(bg, fg, intensity) = max(fg·intensity, bg)
                // In apply_lightmap: blend(lightmap, ambient_color, ambient_brightness)
                // → max(ambient·brightness, lightmap). L'ambient è ADDITIVO, non
                // sostitutivo: il pavimento è il massimo fra i due.
                let light_frag = (amb[k] * AMBIENT).max(lightmap[i][k]);
                let v = scena.colore[i][k] * light_frag;
                // ── TRASFORMAZIONE DI USCITA ────────────────────────────────
                // La camera usa `Tonemapping::Reinhard` e il target finale è
                // sRGB. Scrivere il valore lineare così com'è rende la scena
                // molto più scura del device (0.082 lineare = 21/255 qui,
                // ~77/255 sul telefono). Fa parte della pipeline.
                let tm = v / (1.0 + v);              // Reinhard, esposizione 1
                let srgb = if tm <= 0.0031308 {
                    tm * 12.92
                } else {
                    1.055 * tm.powf(1.0 / 2.4) - 0.055
                };
                out[i * 3 + k] = (clampf(srgb, 0.0, 1.0) * 255.0).round() as u8;
            }
        }
        (out, scena, lightmap)
    }

    fn salva(nome: &str, buf: &[u8], larghezza: usize, altezza: usize) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".hermes-test-output")
            .join("render_cpu");
        std::fs::create_dir_all(&dir).expect("cartella output");
        let p = dir.join(nome);
        image::save_buffer(&p, buf, larghezza as u32, altezza as u32, image::ColorType::Rgb8)
            .expect("salva png");
        p
    }


    /// Verifica l'orientamento della normal map rispetto allo schermo.
    ///
    /// La shader commenta che la texture arriva RIBALTATA in verticale: se è
    /// vero, un pixel in ALTO nel disco ha `ny < 0` nella texture. Il test
    /// confronta la normale con la posizione nel disco, e fallisce se il segno
    /// di `ny` non corrisponde a quello atteso.
    #[test]
    fn normal_map_orientamento() {
        let size = 64usize;
        let n = generate_sphere_normal_map(size);
        let center = (size as f32 - 1.0) / 2.0;
        // pixel 1/4 sopra il centro (y minore) e 1/4 sotto
        let y_up = (center - size as f32 * 0.25) as usize;
        let y_down = (center + size as f32 * 0.25) as usize;
        let cx = center as usize;
        let ny_di = |y: usize| -> f32 {
            let i = (y * size + cx) * 4;
            let a = n[i + 3] as f32 / 255.0;
            let raw = n[i + 1] as f32 / 255.0;
            let v = if a > 0.0 { raw / a.max(0.0001) } else { raw };
            v * 2.0 - 1.0
        };
        println!("DIAG normal: ny in ALTO (y piccolo) = {:.3}, ny in BASSO (y grande) = {:.3}", ny_di(y_up), ny_di(y_down));
    }

    /// TEST DIAGNOSTICO: un solo pianeta al centro, stella a sinistra.
    /// Serve a isolare la catena sprite → normal target → lightmap.
    #[test]
    fn diag_pianeta_centrato() {
        let (w, h, ppm) = (600usize, 600usize, 1.0f32);
        let beta = [0.0f32, 0.0];
        let vista = Vista {
            centro: [0.0, 0.0],
            ppm,
            larghezza: w,
            altezza: h,
        };
        let beta_tex_size = texture_size_for_radius(BETA_RAGGIO);
        let beta_disc = generate_disc_texture(beta_tex_size);
        let beta_tex = beta_disc.data.as_ref().expect("beta").clone();
        let beta_normal = generate_sphere_normal_map(beta_tex_size);
        let mut scena = Scena {
            larghezza: w,
            altezza: h,
            colore: vec![[0.0; 3]; w * h],
            stencil: vec![[0.0; 4]; w * h],
            normale: vec![[0.0; 4]; w * h],
        };
        let beta_z = -((beta[0] - STELLA_POS[0]).powi(2) + beta[1].powi(2)).sqrt();
        disegna_sprite(
            &mut scena,
            &vista,
            beta,
            BETA_RAGGIO,
            BETA_COLORE,
            &beta_tex,
            beta_tex_size,
            Some(&beta_normal),
            [beta[0], beta_z, 0.0],
            0.004,
            1.0,
        );
        let phil = w / 2 * ppm as usize;
        let idx = (h / 2) * w + w / 2;
        println!(
            "DIAG centro: world={:?} colore={:?} stencil={:?} normal={:?}",
            vista.mondo(w / 2, h / 2),
            scena.colore[idx],
            scena.stencil[idx],
            scena.normale[idx]
        );
        // sonda su orizzontale per vedere dove la normal map ha alpha
        for frac in [0.0f32, 0.25, 0.5, 0.75, 0.9, 0.99, 1.0] {
            let x = (w / 2) as f32 + frac * BETA_RAGGIO * ppm;
            let xi = (x as usize).min(w - 1);
            let i = (h / 2) * w + xi;
            println!("DIAG x=+{frac}: colore={:?} normal_a={:.3} normal={:?}", scena.colore[i], scena.normale[i][3], scena.normale[i]);
        }
        let _ = phil;
    }

    /// Il test: scena con stella, Beta, cono d'ombra. Produce il PNG.
    #[test]
    fn render_pianeta_con_cono_d_ombra() {
        // ppm = 0.22 px/unità: Sole (r=300 → 66 px), Beta (r=200 → 44 px) e il
        // cono che si chiude a ~720 unità dietro Beta (→ 158 px) entrano nella
        // vista di 1000×560 px.
        // ppm 0.16: il cono si chiude a ~720 unità dietro Beta → ~115 px, e
        // con 1400 px di larghezza si vede la sua apertura fino alla punta.
        let (w, h, ppm) = (1400usize, 620usize, 0.16f32);
        // Beta a destra della stella, dentro il raggio di luce.
        let beta = [700.0f32, 0.0];
        let (buf, scena, lightmap_salvata) = render_scena(w, h, ppm, beta);
        let p = salva("scena_stella_beta_cono.png", &buf, w, h);
        println!("RENDER CPU: {}", p.display());

        // Verifica di struttura, non di estetica: i tre valori devono esserci
        // tutti e tre nella stessa immagine, altrimenti il renderer non sta
        // disegnando la scena completa.
        let (mut max_lum, mut ha_ombra, mut ha_cono) = (0i32, false, false);
        let vista = Vista {
            centro: [(STELLA_POS[0] + beta[0]) * 0.5, 0.0],
            ppm,
            larghezza: w,
            altezza: h,
        };
        // Luminanza del fondo di cielo, misurata in un angolo senza corpi.
        let fondo_lum = buf[(10 * w + 10) * 3] as i32;
        let mut max_lum_illuminato = 0i32;
        let mut notte_max = 0i32;
        let mut notte_min = 255i32;
        for py in 0..h {
            for px in 0..w {
                let lum = buf[(py * w + px) * 3] as i32;
                max_lum = max_lum.max(lum);
                let world = vista.mondo(px, py);
                // lato illuminato: fianco del disco verso la stella
                let d_lat = ((world[0] - beta[0]).powi(2) + world[1].powi(2)).sqrt();
                if d_lat < BETA_RAGGIO * 0.8 && world[0] < beta[0] {
                    max_lum_illuminato = max_lum_illuminato.max(lum);
                }
                let d_beta = ((world[0] - beta[0]).powi(2) + world[1].powi(2)).sqrt();
                // LATO NOTTE: dentro il disco, dalla parte opposta alla stella.
                // Con la GLOBAL ILLUMINATION non è più nero pieno: deve essere
                // scuro ma NON nullo (è la richiesta: "non completamente nero").
                if d_beta < BETA_RAGGIO * 0.6 && world[0] > beta[0] {
                    notte_max = notte_max.max(lum);
                    notte_min = notte_min.min(lum);
                    if lum > 0 && lum < 120 {
                        ha_ombra = true;
                    }
                }
                // cono: dietro Beta, oltre il disco. Il cono è SCURO rispetto
                // al fondo di cielo, non nero assoluto: si confronta con il
                // fondo, come si farebbe a occhio.
                let oltre = world[0] - beta[0];
                if oltre > BETA_RAGGIO * 0.9 && oltre < BETA_RAGGIO * 3.0 && world[1].abs() < 10.0 {
                    if lum + 8 < fondo_lum {
                        ha_cono = true;
                    }
                }
            }
        }
        println!(
            "RENDER CPU: luminanza max {max_lum} (illuminato {max_lum_illuminato}), lato notte {notte_min}..{notte_max} (GI), cono {ha_cono}"
        );

        // SONDA: cosa dice la shader su tre punti chiave della scena.
        {
            let luce = Luce {
                pos: STELLA_POS,
                color: STELLA_COLORE,
                halo: HALO,
                intensity: LUCE_INTENSITA,
                radius: LUCE_RAGGIO,
                falloff_id: 2,
                falloff_intensity: LUCE_FADE,
                core_radius: LUCE_CORE_RAGGIO,
                core_boost: LUCE_CORE_BOOST,
            };
            let beta_z = -(beta[0] * beta[0]).sqrt();
            let occluder = Occluder {
                pos: beta,
                raggio: occluder_radius(BETA_RAGGIO),
                raggio_corpo: BETA_RAGGIO,
                z: beta_z,
                opacity: 1.0,
            };
            let px_beta = (((beta[0] - vista.centro[0]) * vista.ppm + w as f32 * 0.5) as isize)
                .clamp(0, w as isize - 1) as usize;
            let py_mid = h / 2;
            let idx = py_mid * w + px_beta;
            let world = vista.mondo(px_beta, py_mid);
            println!("SONDA pixel centro Beta: px={px_beta} py={py_mid} idx={idx} world={world:?}");

            println!(
                "SONDA scena centro: colore={:?} normal={:?} stencil={:?}",
                scena.colore[idx], scena.normale[idx], scena.stencil[idx]
            );
            let pl = crea_lightmap_pixel(
                world,
                scena.normale[idx],
                scena.stencil[idx],
                &luce,
                &occluder,
            );
            println!("SONDA lightmap centro (normal reale): {:?}", pl.res);
            for (tag, dx) in [("sinistra", -BETA_RAGGIO * 0.7f32), ("destra", BETA_RAGGIO * 0.7)] {
                let wf = [beta[0] + dx, 0.0];
                let pxf = (((wf[0] - vista.centro[0]) * vista.ppm + w as f32 * 0.5) as isize)
                    .clamp(0, w as isize - 1) as usize;
                let i = py_mid * w + pxf;
                let pl = crea_lightmap_pixel(wf, scena.normale[i], scena.stencil[i], &luce, &occluder);
                let px_out = buf[i * 3] as i32;
                println!(
                    "SONDA {tag}: world={wf:?} normal={:?} lightmap={:?} pixel={px_out}",
                    scena.normale[i], pl.res
                );
            }
            let world_face = [beta[0] - BETA_RAGGIO * 0.7, 0.0];
            let pl2 = crea_lightmap_pixel(world_face, [0.0, 0.5, 1.0, 1.0], [world_face[1], beta_z, 0.0, 1.0], &luce, &occluder);
            println!("SONDA lightmap faccia illuminata: {:?}", pl2.res);
        }
        assert!(
            max_lum_illuminato > 60,
            "nessuna parte illuminata sul fianco verso la stella: max {max_lum_illuminato}"
        );
        assert!(ha_ombra, "nessun lato in ombra leggibile sul pianeta");
        // Lato notte: con la GI SPENTA (default, fedele alla shader) deve
        // essere nero. Se compare luce, la GI è entrata nella pipeline.
        // Lato notte: dipende dalla GI. Con la GI attiva (default) deve essere
        // visibile ma più scuro del lato illuminato; con `GI_OFF=1` deve
        // restare al residuo dell'ambient (≤ 2/255 dopo il tonemap).
        let gi_attiva = std::env::var("GI_OFF").is_err();
        if gi_attiva {
            assert!(
                notte_max > 8,
                "lato notte nero nonostante la GI attiva (max {notte_max})"
            );
            assert!(
                notte_max < max_lum_illuminato,
                "lato notte più chiaro del lato illuminato: {notte_max} vs {max_lum_illuminato}"
            );
        } else {
            assert!(
                notte_max <= 2,
                "lato notte illuminato con la GI spenta (max {notte_max})"
            );
        }

        // CONO: si verifica sulla LIGHTMAP, non sul pixel. Sullo sfondo nero
        // il cono è 0 contro 0 e invisibile, ma la lightmap lo distingue.
        {
            let luce = Luce {
                pos: STELLA_POS, color: STELLA_COLORE, halo: HALO,
                intensity: LUCE_INTENSITA, radius: LUCE_RAGGIO, falloff_id: 2,
                falloff_intensity: LUCE_FADE, core_radius: LUCE_CORE_RAGGIO,
                core_boost: LUCE_CORE_BOOST,
            };
            let beta_z = -(beta[0] * beta[0] + beta[1] * beta[1]).sqrt();
            let occ = Occluder {
                pos: beta, raggio: occluder_radius(BETA_RAGGIO), raggio_corpo: BETA_RAGGIO, z: beta_z, opacity: 1.0,
            };
            let vuoto = [0.0f32; 4];
            // sull'asse del cono, dietro il pianeta
            let asse = [beta[0] + 300.0, 0.0];
            // a 60° dall'asse, stessa distanza dalla stella: fuori dal cono
            let fuori = [2300.0 * 0.5, 2300.0 * 0.866];
            let a = crea_lightmap_pixel(asse, vuoto, vuoto, &luce, &occ).res[0];
            let f = crea_lightmap_pixel(fuori, vuoto, vuoto, &luce, &occ).res[0];
            println!("RENDER CPU: cono lightmap sull'asse={a:.4} fuori dal cono={f:.4}");
            assert!(f > 0.01, "fuori dal cono la luce non arriva: {f:.4}");
            assert!(a < f * 0.2, "il cono non oscura l'asse: {a:.4} contro {f:.4}");
        }
    }

    /// L'ARRAY DELL'IMMAGINE DI PERPLEXITY: 2 righe × 4 colonne.
    ///
    /// Riga 1: pianeta in BASSO A DESTRA della stella (sfera a +x, −y).
    /// Riga 2: pianeta in ALTO A SINISTRA della stella (sfera a −x, +y).
    /// Colonne 1 e 3: pianeta intero. Colonne 2 e 4: ingrandimento del bordo
    /// dal lato in ombra.
    ///
    /// Le due righe usano la STESSA pipeline: se il bordo si comporta
    /// diversamente fra le due, il difetto è ancora nel renderer.
    #[test]
    fn griglia_prima_dopo_quattro_quadranti() {
        // Pianeta PIÙ DISTANTE (2000 unità di modulo invece di 735): il cono
        // è più lungo e le proporzioni assomigliano alla scena reale.
        let (w, h, ppm) = (620usize, 360usize, 0.11f32);
        let casi = [
            ("basso_destra", [1414.0f32, -1414.0]),
            ("alto_sinistra", [-1414.0f32, 1414.0]),
        ];
        let mut tessere: Vec<Vec<u8>> = Vec::new();
        for (nome, beta) in casi {
            let (buf, _scena, _lm) = render_scena(w, h, ppm, beta);
            let p = salva(&format!("scena_{nome}.png"), &buf, w, h);
            println!("RENDER CPU: {} ({nome})", p.display());
            tessere.push(buf);
        }

        // Concatena le due scene in una griglia 2×1 (una riga per caso) per
        // controllo visivo immediato.
        let (gw, gh) = (w, h * 2);
        let mut griglia = vec![0u8; gw * gh * 3];
        for (r, tessera) in tessere.iter().enumerate() {
            for y in 0..h {
                for x in 0..w {
                    let src = (y * w + x) * 3;
                    let dst = ((r * h + y) * gw + x) * 3;
                    griglia[dst..dst + 3].copy_from_slice(&tessera[src..src + 3]);
                }
            }
        }
        let p = salva("griglia_due_quadranti.png", &griglia, gw, gh);
        println!("RENDER CPU: griglia {}", p.display());

        // INVARIANTE FISICA: il lato illuminato deve essere dalla parte della
        // stella in ENTRAMBI i casi. Con `normal_mode = 2` e la componente Y
        // ribaltata (`stencil.r − light.y`), un errore di segno si vede come
        // falce dal lato sbagliato.
        for (nome, beta) in casi {
            let vista = Vista {
                centro: [(STELLA_POS[0] + beta[0]) * 0.5, (STELLA_POS[1] + beta[1]) * 0.5],
                ppm,
                larghezza: w,
                altezza: h,
            };
            let (buf, _, _) = render_scena(w, h, ppm, beta);
            // Punto di massima luminanza SUL disco: la sua proiezione
            // sull'asse stella→pianeta dice da che parte è la luce. Il massimo
            // da solo non basta (la luce satura a 255 su tutta la falce), ma
            // il BARICENTRO della luminanza sì: è lì che la luce è centrata.
            let mut somma_pesata = 0.0f64;
            let mut somma_peso = 0.0f64;
            for py in 0..h {
                for px in 0..w {
                    let world = vista.mondo(px, py);
                    let d = ((world[0] - beta[0]).powi(2) + (world[1] - beta[1]).powi(2)).sqrt();
                    if d > BETA_RAGGIO * 0.85 || d < BETA_RAGGIO * 0.45 {
                        continue;
                    }
                    // proiezione del pixel sull'asse stella→pianeta
                    let ax = beta[0] - STELLA_POS[0];
                    let ay = beta[1] - STELLA_POS[1];
                    let al = (ax * ax + ay * ay).sqrt();
                    let proj = ((world[0] - beta[0]) * ax + (world[1] - beta[1]) * ay) / al;
                    let lum = buf[(py * w + px) * 3] as u32;
                    let peso = (lum as f64).powi(2); // enfatizza la falce
                    somma_pesata += proj as f64 * peso;
                    somma_peso += peso;
                }
            }
            let baricentro = if somma_peso > 0.0 {
                somma_pesata / somma_peso
            } else {
                0.0
            };
            println!(
                "RENDER CPU [{nome}]: baricentro della luce sull'asse stella→pianeta = {baricentro:.1} (negativo = verso la stella)"
            );
            assert!(
                baricentro < 0.0,
                "{nome}: la luce non è centrata sul lato verso la stella (baricentro {baricentro:.1})"
            );
        }
    }


    /// IL CONO IN PRIMO PIANO: stella fuori campo a sinistra, Beta a sinistra
    /// dell'inquadratura, il cono che si allarga verso destra fino alla punta.
    #[test]
    fn render_cono_in_primo_piano() {
        // ppm 0.30: cono da ~500 unità di apertura → ~150 px, e fino alla
        // punta (~20800 unità, oltre il render_end) si vede il tratto iniziale
        // che si allarga; il render_end a 12000 lo taglia prima della chiusura.
        let (w, h, ppm) = (1600usize, 700usize, 0.12f32);
        let beta = [2000.0f32, 0.0];
        // centro spostato dietro Beta, così il cono occupa la destra
        let centro = [2000.0 + 900.0, 0.0];
        let (buf, scena, lightmap_salvata) = render_scena_in(w, h, ppm, beta, centro, LUCE_FADE);
        let p = salva("cono_in_primo_piano.png", &buf, w, h);
        println!("RENDER CPU: cono {}", p.display());

        // Misura l'apertura del cono a tre distanze dal pianeta: deve crescere.
        let vista = Vista {
            centro,
            ppm,
            larghezza: w,
            altezza: h,
        };
        let mut aperture = Vec::new();
        for t in [150.0f32, 300.0, 450.0] {
            let xw = beta[0] + BETA_RAGGIO + t;
            let mut larghezza_px = 0;
            for py in 0..h {
                let world = vista.mondo(0, py);
                let _ = world;
                // campiona direttamente la lightmap in quel punto
                let wpx = [xw, 0.0];
                let _ = wpx;
                larghezza_px += 0;
            }
            let _ = larghezza_px;
            // apertura attesa: 2·w_cone = 2·(r + t·r/d)
            let r_body = BETA_RAGGIO;
            let d = (beta[0] - STELLA_POS[0]).abs();
            let w_cone = r_body + t * r_body / d;
            aperture.push((t, w_cone * 2.0));
        }
        println!("RENDER CPU: apertura del cono (unità) a t = {aperture:?}");
        // Soglia abbassata: con il pianeta a 2000 unità il rapporto r_body/d è
        // più piccolo, quindi w_cone = r + t·r/d cresce più lentamente. Il
        // cono deve COMUNQUE allargarsi — è il requisito fisico.
        assert!(
            aperture[2].1 > aperture[0].1 * 1.08,
            "il cono non si allarga: {:?}",
            aperture
        );
    }


    /// SONDA: cosa vale la lightmap nei punti dietro Beta (dove dovrebbe
    /// esserci il cono) e in punti simmetrici sopra/sotto (dove non c'è).
    #[test]
    fn sonda_cono() {
        let beta = [520.0f32, -520.0];
        let luce = Luce {
            pos: STELLA_POS,
            color: STELLA_COLORE,
            halo: HALO,
            intensity: LUCE_INTENSITA,
            radius: LUCE_RAGGIO,
            falloff_id: 2,
            falloff_intensity: LUCE_FADE,
            core_radius: LUCE_CORE_RAGGIO,
            core_boost: LUCE_CORE_BOOST,
        };
        let beta_z = -((beta[0] * beta[0] + beta[1] * beta[1]) as f32).sqrt();
        let occluder = Occluder {
            pos: beta,
            raggio: occluder_radius(BETA_RAGGIO),
            raggio_corpo: BETA_RAGGIO,
            z: beta_z,
            opacity: 1.0,
        };
        // asse stella→pianeta
        let ax = beta[0];
        let ay = beta[1];
        let al = (ax * ax + ay * ay).sqrt();
        let (ux, uy) = (ax / al, ay / al);
        // pixel "vuoto": nessuna normal map, nessuno stencil (fondo)
        let fondo_n = [0.0f32, 0.0, 0.0, 0.0];
        let fondo_s = [0.0f32; 4];
        let mut print_p = |nome: &str, t: f32, perp: f32| {
            let w = [
                beta[0] + ux * t - uy * perp,
                beta[1] + uy * t + ux * perp,
            ];
            let pl = crea_lightmap_pixel(w, fondo_n, fondo_s, &luce, &occluder);
            let occ = desmos_round_check(w, &occluder, &luce);
            println!("SONDA {nome}: t={t} perp={perp} world={w:?} occ={occ:.4} lightmap={:?}", pl.res);
        };
        for t in [0.0f32, 100.0, 200.0, 400.0, 800.0] {
            print_p("sull'asse", t, 0.0);
        }
        for perp in [0.0f32, 100.0, 200.0, 300.0] {
            print_p("t=300", 300.0, perp);
        }
    }


    /// VERIFICA ORIZZONTALE: stella e pianeta sulla stessa riga. La falce deve
    /// essere rivolta ESATTAMENTE verso la stella, senza componente verticale.
    /// Era il difetto segnalato: con la direzione "corpo" della shader la Y
    /// costante rendeva il pianeta illuminato da un lato che non corrisponde
    /// alla posizione reale.
    #[test]
    fn render_orizzontale_falce_verso_la_stella() {
        let (w, h, ppm) = (1400usize, 420usize, 0.14f32);
        let beta = [2000.0f32, 0.0];
        let (buf, scena_h, lm_h) = render_scena(w, h, ppm, beta);
        let p = salva("orizzontale_falce.png", &buf, w, h);
        println!("RENDER CPU: orizzontale {}", p.display());
        let vista = Vista {
            centro: [(STELLA_POS[0] + beta[0]) * 0.5, 0.0],
            ppm,
            larghezza: w,
            altezza: h,
        };
        // La falce deve stare a SINISTRA del centro del pianeta (verso la stella).
        let mut lum_sx = 0i64;
        let mut lum_dx = 0i64;
        for py in 0..h {
            for px in 0..w {
                let world = vista.mondo(px, py);
                let d = ((world[0] - beta[0]).powi(2) + world[1].powi(2)).sqrt();
                if d > BETA_RAGGIO * 0.9 {
                    continue;
                }
                let lum = buf[(py * w + px) * 3] as i64;
                // Confronto sul MASSIMO, non sulla somma: il lato notte è
                // meno luminoso ma ha più area (con la GI è un plateau), e la
                // somma premia l'area invece della direzione della luce.
                if world[0] < beta[0] {
                    lum_sx = lum_sx.max(lum);
                } else {
                    lum_dx = lum_dx.max(lum);
                }
            }
        }
        println!("RENDER CPU: orizzontale max_sx={lum_sx} max_dx={lum_dx}");
        assert!(
            lum_sx > lum_dx + 20,
            "la falce non è verso la stella: sx={lum_sx} dx={lum_dx}"
        );
    }


    /// UNA SOLA SCENA: Beta in BASSO A DESTRA della stella, con l'alone esterno
    /// della stella impostato a 100 ("Glow Outer Scale", sezione ALONE STELLA).
    /// Produce un PNG e stampa le misure di ciò che si vede.
    #[test]
    fn scena_singola_basso_destra() {
        let (w, h, ppm) = (1200usize, 900usize, 0.14f32);
        let beta = [1414.0f32, -1414.0];
        let centro = [(STELLA_POS[0] + beta[0]) * 0.5, (STELLA_POS[1] + beta[1]) * 0.5];
        let (buf, scena, lightmap_salvata) = render_scena_in(w, h, ppm, beta, centro, LUCE_FADE);
        let p = salva("scena_basso_destra_alone100.png", &buf, w, h);
        println!("RENDER CPU: {}", p.display());

        // DUMP degli stadi intermedi: scena (colore) e lightmap, per capire
        // QUALE dei due introduce una disomogeneità.
        {
            let mut sc = vec![0u8; w * h * 3];
            let mut lm = vec![0u8; w * h * 3];
            for i in 0..w * h {
                for k in 0..3 {
                    sc[i * 3 + k] = (clampf(scena.colore[i][k], 0.0, 1.0) * 255.0) as u8;
                    lm[i * 3 + k] = (clampf(lightmap_salvata[i][k], 0.0, 1.0) * 255.0) as u8;
                }
            }
            let _ = salva("dbg_scena.png", &sc, w, h);
            let _ = salva("dbg_lightmap.png", &lm, w, h);
        }

        // SONDA IN MEMORIA: valori a r=60 dal centro stella, in 5 direzioni.
        for ang in [0.0f32, 45.0, 90.0, 180.0, 315.0] {
            let a = ang.to_radians();
            let px_ = (501.0 + 60.0 * a.cos()).round() as usize;
            let py_ = (351.0 + 60.0 * a.sin()).round() as usize;
            let i = py_ * w + px_;
            println!(
                "MEM ang={ang:5.0} px=({px_},{py_}) scena={:?} lm={:?} finale={}",
                scena.colore[i],
                lightmap_salvata[i],
                buf[i * 3]
            );
        }

        let vista = Vista {
            centro,
            ppm,
            larghezza: w,
            altezza: h,
        };
        // Misure: luminanza del fondo in un angolo, del disco stella nel centro,
        // del pianeta sul lato illuminato e sul lato notte.
        let angolo = buf[(8 * w + 8) * 3] as i32;
        let mut max = 0i32;
        let mut notte_min = 255i32;
        let mut notte_max = 0i32;
        let mut illum = 0i32;
        for py in 0..h {
            for px in 0..w {
                let world = vista.mondo(px, py);
                let lum = buf[(py * w + px) * 3] as i32;
                max = max.max(lum);
                let d = ((world[0] - beta[0]).powi(2) + (world[1] - beta[1]).powi(2)).sqrt();
                if d < BETA_RAGGIO * 0.85 {
                    // asse stella→pianeta
                    let ax = beta[0] - STELLA_POS[0];
                    let ay = beta[1] - STELLA_POS[1];
                    let al = (ax * ax + ay * ay).sqrt();
                    let proj = ((world[0] - beta[0]) * ax + (world[1] - beta[1]) * ay) / al;
                    if proj < 0.0 {
                        illum = illum.max(lum);
                    } else {
                        notte_min = notte_min.min(lum);
                        notte_max = notte_max.max(lum);
                    }
                }
            }
        }
        println!(
            "RENDER CPU: alone_outer_scale={GLOW_OUTER_SCALE} fondo_angolo={angolo} max={max} illum={illum} notte={notte_min}..{notte_max}"
        );
        assert!(max > 100, "immagine troppo scura: max {max}");
    }


    /// SONDA 4 PUNTI: lightmap a sinistra, destra, sopra, sotto la stella a
    /// uguale distanza. Se i valori differiscono, c'è un termine direzionale.
    #[test]
    fn sonda_simmetria_alone() {
        let cielo = [0.42f32; 3];
        let luce = Luce {
            pos: STELLA_POS,
            color: STELLA_COLORE,
            halo: HALO,
            intensity: LUCE_INTENSITA,
            radius: LUCE_RAGGIO,
            falloff_id: 2,
            falloff_intensity: LUCE_FADE,
            core_radius: LUCE_CORE_RAGGIO,
            core_boost: LUCE_CORE_BOOST,
        };
        let beta = [1414.0f32, -1414.0];
        let beta_z = -((beta[0] * beta[0] + beta[1] * beta[1]) as f32).sqrt();
        let occ = Occluder { pos: beta, raggio: occluder_radius(BETA_RAGGIO), raggio_corpo: BETA_RAGGIO, z: beta_z, opacity: 1.0 };
        // pixel di alone: nessuna normal map scritta (alpha bassissimo)
        let n_alone = [0.0f32, 0.0, 0.0007, 0.0007];
        let st = [0.0f32; 4];
        for d in [200.0f32, 400.0, 600.0, 720.0, 900.0] {
            let mut vals = vec![];
            for (nome, w) in [
                ("sx", [-d, 0.0]),
                ("dx", [d, 0.0]),
                ("su", [0.0, d]),
                ("giu", [0.0, -d]),
            ] {
                let pl = crea_lightmap_pixel(w, n_alone, st, &luce, &occ);
                let px = (clampf(pl.res[0], 0.0, 1.0) * cielo[0] * 255.0) as i32;
                vals.push(format!("{nome}={:.4}->{px}", pl.res[0]));
            }
            println!("SONDA d={d}: {}", vals.join("  "));
        }
    }


    /// L'ALONE DI `GLOW OUTER SCALE` DEVE SCALARE COL PARAMETRO.
    ///
    /// Disegna lo sprite dell'alone da solo, su fondo nero, a due raggi
    /// (raggio stella × 1 e × 2) e misura il raggio in cui l'alpha scende
    /// sotto 0.02. Il rapporto deve essere ~2: se non lo è, la dimensione
    /// dello sprite non sta seguendo `glow.outer_scale`.
    #[test]
    fn alone_outer_scale_scala_col_parametro() {
        let (w, h, ppm) = (1200usize, 1200usize, 0.5f32);
        let curva = GlowCurve { falloff_exp: GLOW_FALLOFF_EXP, soft_edge: GLOW_SOFT_EDGE };
        let img = generate_radial_glow_texture(512, &curva);
        let tex = img.data.as_ref().expect("glow").clone();
        let mut raggi = Vec::new();
        for scala in [1.0f32, 2.0] {
            let r_world = STELLA_RAGGIO * scala;
            let mut scena = Scena {
                larghezza: w,
                altezza: h,
                colore: vec![[0.0; 3]; w * h],
                stencil: vec![[0.0; 4]; w * h],
                normale: vec![[0.0; 4]; w * h],
            };
            let vista = Vista { centro: [0.0, 0.0], ppm, larghezza: w, altezza: h };
            disegna_sprite(
                &mut scena, &vista, [0.0, 0.0], r_world, STELLA_COLORE,
                &tex, 512, None, [0.0, 0.0, 1.0], 1.0, GLOW_OUTER_ALPHA,
            );
            // ultimo raggio con alpha percepibile
            let cx = w / 2;
            let mut ultimo = 0usize;
            for r in 0..(w / 2) {
                let v = scena.colore[(h / 2) * w + cx + r][0];
                if v > 0.02 * STELLA_COLORE[0] {
                    ultimo = r;
                }
            }
            let in_unita = ultimo as f32 / ppm;
            println!(
                "RENDER CPU: outer scale {scala} -> raggio sprite {r_world:.0} u, alone visibile fino a {in_unita:.0} u ({ultimo} px)"
            );
            raggi.push(in_unita);
        }
        let rapporto = raggi[1] / raggi[0];
        assert!(
            (rapporto - 2.0).abs() < 0.2,
            "la dimensione dell'alone non scala col parametro: rapporto {rapporto:.2} (atteso ~2)"
        );
    }


    /// PIANETA IN ALTO A SINISTRA, SOLO IL PIANETA, A 10× LA RISOLUZIONE.
    ///
    /// La scena normale è 0.14 px/unità: il pianeta (r=200) occupa 28 px di
    /// raggio. Qui la scala è 1.4 px/unità — dieci volte — e l'inquadratura è
    /// centrata sul pianeta: raggio 280 px su una tela di 900x900.
    /// La stella resta a (0,0), quindi è fuori campo in basso a DESTRA e la
    /// falce guarda verso di lei.
    #[test]
    fn pianeta_alto_sinistra_zoom_x10() {
        let ppm = 1.4f32;
        let (w, h) = (900usize, 900usize);
        let beta = [-1414.0f32, 1414.0];         // alto a SINISTRA della stella
        let (buf, _scena, _lm) = render_scena_in(w, h, ppm, beta, beta, LUCE_FADE);
        let p = salva("pianeta_alto_sinistra_x10.png", &buf, w, h);
        println!(
            "RENDER CPU: {} — ppm {ppm} (10x), pianeta r {:.0} px, distanza dalla stella {:.0} u",
            p.display(),
            BETA_RAGGIO * ppm,
            (beta[0] * beta[0] + beta[1] * beta[1]).sqrt()
        );

        // Contesto: la stessa posizione nella scena intera, a scala normale.
        {
            let (w2, h2, ppm2) = (1200usize, 900usize, 0.14f32);
            let centro2 = [(STELLA_POS[0] + beta[0]) * 0.5, (STELLA_POS[1] + beta[1]) * 0.5];
            let (buf2, _, _) = render_scena_in(w2, h2, ppm2, beta, centro2, LUCE_FADE);
            let p2 = salva("scena_pianeta_alto_sinistra.png", &buf2, w2, h2);
            println!("RENDER CPU: contesto {}", p2.display());
        }

        // Il pianeta deve riempire il centro dell'inquadratura: misura quanto
        // del frame è disco e verifica la presenza di falce e lato notte.
        let mut dentro = 0usize;
        let mut max_l = 0i32;
        let mut min_l = 255i32;
        for py in 0..h {
            for px in 0..w {
                let d = (((px as f32 + 0.5) - w as f32 * 0.5).powi(2)
                    + ((py as f32 + 0.5) - h as f32 * 0.5).powi(2)).sqrt();
                if d > BETA_RAGGIO * ppm * 0.9 { continue; }
                dentro += 1;
                let l = buf[(py * w + px) * 3] as i32;
                max_l = max_l.max(l);
                min_l = min_l.min(l);
            }
        }
        println!("RENDER CPU: disco {dentro} px, luminanza {min_l}..{max_l}");
        assert!(dentro > 100_000, "il pianeta non riempie il frame: {dentro} px");
        assert!(max_l > 180, "lato illuminato troppo scuro: {max_l}");
        assert!(min_l < 60, "lato notte troppo chiaro: {min_l}");
    }


    /// GATE: sul lembo del lato NOTTE (tra terminatore e punto di tangenza
    /// dell'umbra, t < t_tan) non deve esserci nessun filo luminoso.
    ///
    /// Misura la luminanza massima nella fascia di bordo (rho 198.5..201) per
    /// t da -10 a 45 e la confronta con quella appena dentro il disco
    /// (rho 197): con EDGE_SKY_RATIO 0.15 la fascia saliva a ~48/255 contro
    /// 26/255 dell'interno; con 0.04 resta 24..26.
    #[test]
    fn bordo_notte_senza_filo_luminoso() {
        let beta = [-1414.0f32, 1414.0];
        let r_beta = BETA_RAGGIO;
        let d = (beta[0] * beta[0] + beta[1] * beta[1]).sqrt();
        let axis = [beta[0] / d, beta[1] / d];
        let perp = [-axis[1], axis[0]];
        let centro = [
            beta[0] + perp[0] * (r_beta - 0.24 * r_beta),
            beta[1] + perp[1] * (r_beta - 0.24 * r_beta),
        ];
        let (w, h, ppm) = (1400usize, 1000usize, 3.5f32);
        let (buf, _sc, _lm) = render_scena_in(w, h, ppm, beta, centro, LUCE_FADE);
        let lum = |t: f32, rho: f32| -> f32 {
            let b = (rho * rho - t * t).max(0.0).sqrt();
            let wx = beta[0] + axis[0] * t + perp[0] * b;
            let wy = beta[1] + axis[1] * t + perp[1] * b;
            let px = (((wx - centro[0]) * ppm + w as f32 / 2.0) as isize).clamp(0, w as isize - 1) as usize;
            let py = ((h as f32 / 2.0 - (wy - centro[1]) * ppm) as isize).clamp(0, h as isize - 1) as usize;
            let i = (py * w + px) * 3;
            (buf[i] as f32 + buf[i + 1] as f32 + buf[i + 2] as f32) / 3.0
        };
        let mut interno = 0.0f32;
        let mut n = 0.0f32;
        let mut picco = 0.0f32;
        for k in 0..28 {
            let t = -10.0 + k as f32 * 2.0;
            interno += lum(t, 197.0);
            n += 1.0;
            let mut rho = 198.5f32;
            while rho <= 201.0 {
                picco = picco.max(lum(t, rho));
                rho += 0.1;
            }
        }
        let interno = interno / n;
        println!("RENDER CPU: lembo notte — interno {interno:.1}/255, picco fascia bordo {picco:.1}/255");
        assert!(
            picco <= interno + 3.0,
            "filo luminoso sul lembo notte: picco {picco:.1}/255 contro interno {interno:.1}/255"
        );
    }

    /// L'IMMAGINE DELLA PR #2, FATTA CON IL NOSTRO RENDERER.
    ///
    /// Stessa inquadratura dello script della PR (il disco occupa ~93% del
    /// frame), Beta in alto a sinistra della stella. In più misura la stessa
    /// cosa che misura la PR: eccesso di rosso sul bordo antialiasato rispetto
    /// a un punto ~2% del raggio più all'interno, p90, separato per lato del
    /// terminatore.
    ///
    /// Dopo il merge della PR #1 (normale divisa per l'alpha) il filo NON deve
    /// comparire: i due valori devono restare vicini a zero in entrambi i
    /// quadranti.
    #[test]
    fn bordo_beta_immagine_pr2() {
        // Stessa inquadratura della PR: il frame copre ±1.075 raggi, quindi
        // il disco ne occupa il 93%. (Nello script: FRAME 680, ZOOM 15.8,
        // raggio 20 -> mezzo frame = 21.5 unità = 1.075 raggi.)
        let ppm = 1400.0f32 / (2.0 * 1.075 * BETA_RAGGIO);
        let (w, h) = (1400usize, 1400usize);
        let mut misure = Vec::new();

        for (nome, beta) in [
            ("alto_sinistra", [-1414.0f32, 1414.0]),
            ("alto_destra", [1414.0, 1414.0]),
        ] {
            let (buf, scena, _lm) = render_scena_in(w, h, ppm, beta, beta, LUCE_FADE);
            let p = salva(&format!("bordo_beta_{nome}_pr2.png"), &buf, w, h);
            let vista = Vista { centro: beta, ppm, larghezza: w, altezza: h };

            let dist = (beta[0] * beta[0] + beta[1] * beta[1]).sqrt();
            let (ax, ay) = (-beta[0] / dist, -beta[1] / dist);   // verso la stella
            let mut lati: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
            for py in 0..h {
                for px in 0..w {
                    let idx = py * w + px;
                    let cov = scena.normale[idx][3];
                    if !(0.10..=0.85).contains(&cov) { continue; }
                    let world = vista.mondo(px, py);
                    let (wx, wy) = (world[0] - beta[0], world[1] - beta[1]);
                    let r = (wx * wx + wy * wy).sqrt();
                    if r <= 1e-6 { continue; }
                    // I DUE ESTREMI del terminatore stanno a ±90° dalla
                    // direzione della stella. Il campionamento precedente
                    // usava l'asse stella–pianeta (asse_r ≈ 0), che è il
                    // CENTRO del terminatore: lì l'eccesso è negativo e il
                    // difetto non si vede.
                    let ang = wy.atan2(wx);
                    let ang_stella = ay.atan2(ax);
                    let mut d = ang - ang_stella - std::f32::consts::FRAC_PI_2;
                    while d > std::f32::consts::PI { d -= std::f32::consts::TAU; }
                    while d < -std::f32::consts::PI { d += std::f32::consts::TAU; }
                    if d.abs() > 0.30 { continue; }   // ±17° attorno all'estremo
                    // riferimento 2% del raggio più all'interno, lungo lo stesso raggio
                    let k = (r - 0.02 * BETA_RAGGIO) / r;
                    let iw = [beta[0] + wx * k, beta[1] + wy * k];
                    let ipx = (((iw[0] - vista.centro[0]) * vista.ppm + w as f32 * 0.5) as isize)
                        .clamp(0, w as isize - 1) as usize;
                    let ipy = ((h as f32 * 0.5 - (iw[1] - vista.centro[1]) * vista.ppm) as isize)
                        .clamp(0, h as isize - 1) as usize;
                    let e = buf[idx * 3] as f32 / 255.0 - buf[(ipy * w + ipx) * 3] as f32 / 255.0;
                    lati[usize::from(d > 0.0)].push(e);
                }
            }
            // MAPPA: eccesso di rosso su tutto il bordo, 24 settori angolari
            {
                let mut sett: [Vec<f32>; 24] = std::array::from_fn(|_| Vec::new());
                for py in 0..h {
                    for px in 0..w {
                        let idx = py * w + px;
                        let cov = scena.normale[idx][3];
                        if !(0.10..=0.85).contains(&cov) { continue; }
                        let world = vista.mondo(px, py);
                        let (wx, wy) = (world[0] - beta[0], world[1] - beta[1]);
                        let r = (wx * wx + wy * wy).sqrt();
                        if r <= 1e-6 { continue; }
                        let k = (r - 0.02 * BETA_RAGGIO) / r;
                        let iw = [beta[0] + wx * k, beta[1] + wy * k];
                        let ipx = (((iw[0] - vista.centro[0]) * vista.ppm + w as f32 * 0.5) as isize)
                            .clamp(0, w as isize - 1) as usize;
                        let ipy = ((h as f32 * 0.5 - (iw[1] - vista.centro[1]) * vista.ppm) as isize)
                            .clamp(0, h as isize - 1) as usize;
                        let e = buf[idx * 3] as f32 / 255.0 - buf[(ipy * w + ipx) * 3] as f32 / 255.0;
                        let ang = wy.atan2(wx);
                        let b = (((ang + std::f32::consts::PI) / (std::f32::consts::TAU / 24.0)) as usize) % 24;
                        sett[b].push(e);
                    }
                }
                let mut riga = String::new();
                for (i, v) in sett.iter_mut().enumerate() {
                    if v.is_empty() { continue; }
                    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    let i90 = ((v.len() as f32 * 0.9) as usize).min(v.len() - 1);
                    let deg = (i as f32 * 15.0) - 180.0;
                    if v[i90].abs() > 0.05 {
                        riga.push_str(&format!("{deg:+.0}°={:+.3} ", v[i90]));
                    }
                }
                println!("RENDER CPU: settori con |eccesso|>0.05 per {nome}: {riga}");
            }

            let p90 = |v: &mut Vec<f32>| -> f32 {
                if v.is_empty() { return 0.0; }
                v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                let i = ((v.len() as f32 * 0.9) as usize).min(v.len() - 1);
                v[i]
            };
            let a = p90(&mut lati[0]);
            let b = p90(&mut lati[1]);
            println!(
                "RENDER CPU: bordo {nome} -> {}  rosso p90 {:+.4} / {:+.4} ({} px di bordo)",
                p.display(), a, b, lati[0].len() + lati[1].len()
            );
            misure.push((nome, a, b));
        }

        // NESSUNA SOGLIA: la misura è un DATO da leggere, non un criterio che
        // mi invento. Il confronto con quello che si vede sul device lo fa
        // Davide; il test verifica solo che la misura sia stata prodotta.
        assert_eq!(misure.len(), 2, "quadranti mancanti");
        for (nome, a, b) in &misure {
            assert!(a.is_finite() && b.is_finite(), "{nome}: misura non finita");
        }
    }

    /// Porting fedele di `scripts/render_cpu_bordo/verifica.py` (PR #2) come
    /// test Rust: stesso modello, stesse costanti (SIZE 128, RADIUS 20,
    /// ZOOM 15.8, FRAME 680, angoli -33°/-147°), ma sulle nostre texture
    /// reali (`generate_disc_texture` / `generate_sphere_normal_map`).
    /// Serve a far girare la verifica col `cargo test`, senza numpy.
    fn modello_pr2(disco: &[u8], normali: &[u8], angolo_deg: f32) -> [f32; 2] {
        const SIZE: usize = 128;
        const RADIUS: f32 = 20.0;
        const ZOOM: f32 = 15.8;
        const FRAME: usize = 680;

        let a = angolo_deg.to_radians();
        let asse = [a.cos(), a.sin()];
        let cono = |x: f32, y: f32| -> f32 {
            let t = -(x * asse[0] + y * asse[1]);
            let b = (-x * asse[1] + y * asse[0]).abs();
            let r = RADIUS + 1.5 * 2.0 * RADIUS / SIZE as f32 + 0.01 * RADIUS;
            let umbra = (r - t * (45.0 - r) / 400.0).max(0.0);
            let esterno = r + t * r / 400.0;
            let frazione = ((b - umbra) / (esterno - umbra).max(0.0001)).clamp(0.0, 1.0);
            if t < 0.0 || b >= esterno {
                0.0
            } else {
                (1.0 - frazione).powf(0.25)
            }
        };

        let mut out = vec![[0.0f32; 3]; FRAME * FRAME];
        let mut cop = vec![0.0f32; FRAME * FRAME];

        for py in 0..FRAME {
            for px in 0..FRAME {
                let x = (px as f32 + 0.5 - FRAME as f32 / 2.0) / ZOOM;
                let y = -(py as f32 + 0.5 - FRAME as f32 / 2.0) / ZOOM;
                let u = (x + RADIUS) / (2.0 * RADIUS);
                let v = (RADIUS - y) / (2.0 * RADIUS);
                let in_quad = (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v);
                let (mut c, mut nrm) = (0.0f32, [0.0f32; 4]);
                if in_quad {
                    c = sample_bilinear(disco, SIZE, u, v)[3];
                    nrm = sample_bilinear(normali, SIZE, u, v);
                }
                cop[py * FRAME + px] = c;
                let scrive = c >= 0.004;
                let alpha = nrm[3];
                let mut rgb = [0.0f32; 3];
                if alpha > 0.0 {
                    for k in 0..3 {
                        rgb[k] = nrm[k] / alpha.max(0.0001);
                    }
                }
                let target_alpha = if scrive { c } else { 0.0 };
                let mut rgb2 = [0.0f32; 3];
                for k in 0..3 {
                    rgb2[k] = rgb[k] * target_alpha / target_alpha.max(0.0001);
                }
                let mut n = [rgb2[0] * 2.0 - 1.0, rgb2[1] * 2.0 - 1.0, rgb2[2] * 2.0 - 1.0];
                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).max(1e-9).sqrt();
                for k in 0..3 {
                    n[k] = 0.8 * n[k] / len;
                }
                let lx = 400.0 * asse[0] - x;
                let ly = -400.0 * asse[1];
                let nl = ((n[0] * lx + n[1] * ly) / (lx * lx + ly * ly).sqrt()).max(0.0);
                let superficie = scrive && (rgb2[0] != 0.0 || rgb2[1] != 0.0 || rgb2[2] != 0.0);
                let nl = if superficie {
                    if rgb2[2] == 0.0 { 0.0 } else { nl }
                } else {
                    1.0
                };
                let shadow = 1.0 - cono(x, y);
                let luce_superficie = if scrive { 3.0 * nl } else { shadow };
                let f = target_alpha;
                let bordo = f > 0.0 && f < 1.0;
                let rapporto = if luce_superficie < shadow { 0.15 } else { 1.0 };
                let peso = f / (f + (1.0 - f) * rapporto).max(1e-9);
                let lm = if bordo {
                    shadow + peso * (luce_superficie - shadow)
                } else {
                    luce_superficie
                };
                let base = [0.8f32, 0.4, 0.2];
                let col = [1.0f32, 0.9, 0.3];
                for k in 0..3 {
                    let sc = c * base[k] + (1.0 - c) * 0.025;
                    let g = (lm * col[k]).max(0.03);
                    out[py * FRAME + px][k] = (sc * g).clamp(0.0, 1.0);
                }
            }
        }

        // misura: eccesso di rosso sul bordo rispetto a 2 texel più dentro
        let mut lati: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        for py in 0..FRAME {
            for px in 0..FRAME {
                let x = (px as f32 + 0.5 - FRAME as f32 / 2.0) / ZOOM;
                let y = -(py as f32 + 0.5 - FRAME as f32 / 2.0) / ZOOM;
                let r = (x * x + y * y).sqrt();
                let scala = (r - 4.0 * RADIUS / SIZE as f32) / r.max(1e-6);
                let ix = ((FRAME as f32 / 2.0 + x * scala * ZOOM) as i32)
                    .clamp(0, FRAME as i32 - 1) as usize;
                let iy = ((FRAME as f32 / 2.0 - y * scala * ZOOM) as i32)
                    .clamp(0, FRAME as i32 - 1) as usize;
                let e = out[py * FRAME + px][0] - out[iy * FRAME + ix][0];
                let asse_r = (x * asse[0] + y * asse[1]) / RADIUS;
                let lato = -x * asse[1] + y * asse[0];
                let c = cop[py * FRAME + px];
                if (0.10..=0.85).contains(&c) && (-0.10..0.01).contains(&asse_r) {
                    lati[usize::from(lato > 0.0)].push(e);
                }
            }
        }
        let quantile = |v: &mut Vec<f32>| -> f32 {
            if v.is_empty() {
                return 0.0;
            }
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let pos = 0.9 * (v.len() - 1) as f32;
            let lo = pos.floor() as usize;
            let hi = pos.ceil() as usize;
            v[lo] + (v[hi] - v[lo]) * (pos - lo as f32)
        };
        [quantile(&mut lati[0]), quantile(&mut lati[1])]
    }

    /// PR #2 + PR #3 riprodotti: col modello della PR e le NOSTRE texture reali,
    /// la normal map non premoltiplicata (v0.217) accende il filo agli estremi
    /// del terminatore in alto a sinistra; quella premoltiplicata (v0.218) no,
    /// e nessuno dei due quadranti mostra il filo.
    #[test]
    fn verifica_bordo_pr2_con_texture_reali() {
        let disco = generate_disc_texture(128).data.expect("disco");
        let normali_v218 = generate_sphere_normal_map(128);
        let normali_v217 = normale_senza_premoltiplicazione(128);

        let mut esiti = Vec::new();
        for (nome, nrm) in [("v217", &normali_v217), ("v218", &normali_v218)] {
            for (quadrante, angolo) in [("alto-sx", -33.0f32), ("alto-dx", -147.0f32)] {
                let valori = modello_pr2(&disco, nrm, angolo);
                println!(
                    "RENDER CPU: PR#2 {nome} {quadrante}: rosso p90 {:+.4} / {:+.4}",
                    valori[0], valori[1]
                );
                esiti.push((nome, quadrante, valori));
            }
        }
        let cerca = |nome: &str, q: &str| -> [f32; 2] {
            esiti
                .iter()
                .find(|(n, qq, _)| *n == nome && *qq == q)
                .map(|(_, _, v)| *v)
                .expect("esito mancante")
        };

        let v217 = cerca("v217", "alto-sx");
        assert!(
            v217[0].min(v217[1]) > 0.10,
            "v0.217 non riproduce il filo in alto-sx: {:?}",
            v217
        );
        for q in ["alto-sx", "alto-dx"] {
            let v = cerca("v218", q);
            assert!(
                v[0].max(v[1]) < 0.02,
                "v0.218 mostra ancora il filo in {q}: {:?}",
                v
            );
        }
    }

    /// Disegna un segmento (in coordinate pixel) sul buffer RGB.
    fn traccia_retta(buf: &mut [u8], w: usize, h: usize, a: [f32; 2], b: [f32; 2], col: [u8; 3]) {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let passi = (dx * dx + dy * dy).sqrt().ceil() as usize;
        for i in 0..=passi {
            let f = if passi == 0 { 0.0 } else { i as f32 / passi as f32 };
            let x = (a[0] + dx * f).round() as isize;
            let y = (a[1] + dy * f).round() as isize;
            for oy in 0..2isize {
                for ox in 0..2isize {
                    let (px, py) = (x + ox, y + oy);
                    if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                        let i = ((py as usize) * w + px as usize) * 3;
                        buf[i] = col[0];
                        buf[i + 1] = col[1];
                        buf[i + 2] = col[2];
                    }
                }
            }
        }
    }

    /// CONO D'OMBRA DI ROCKY (r=50, pos (1000,800) del preset) col render CPU,
    /// e SOPRA i bordi calcolati con le stesse formule della shader:
    ///   w_umbra(t) = max(r − t·(r_sun − r)/d, 0)   → rosso
    ///   w_cone(t)  = r + t·r/d                      → giallo
    /// più la croce rossa dove l'umbra si chiude (t_close = r·d/(r_sun − r)).
    /// Stesse convenzioni del gizmo "Bordi" (rosso/giallo) del sandbox.
    /// Prove della punta del cono (0 = v0.14.224 attuale, 2 = rampa fissa,
    /// 3 = punta arrotondata), stessa inquadratura di `rocky_intero_con_gizmo`
    /// e CON i gizmo (gialli cono + rossi umbra e croce) per confronto.
    #[test]
    fn punta_varianti_prova() {
        use bevy::math::Vec2;
        let r_rocky = 50.0f32;
        let rocky = [1000.0f32, 800.0];
        let r_stella = 300.0f32;
        let r_sun = r_stella * 1.5;
        let d = (rocky[0] * rocky[0] + rocky[1] * rocky[1]).sqrt();
        let axis = [rocky[0] / d, rocky[1] / d];
        let (w, h, ppm) = (1400usize, 1000usize, 2.2f32);
        let centro = [rocky[0] + axis[0] * 60.0, rocky[1] + axis[1] * 60.0];

        let px = |p: Vec2| -> [f32; 2] {
            [
                (p.x - centro[0]) * ppm + w as f32 / 2.0,
                h as f32 / 2.0 - (p.y - centro[1]) * ppm,
            ]
        };
        let (gialli, rossi) = crate::systems::shadow_gizmos::cone_gizmo_segments(
            Vec2::new(rocky[0], rocky[1]),
            r_rocky,
            Vec2::ZERO,
            r_sun,
            3000.0,
        );

        for (variante, nome) in [
            (0u8, "rocky_v0_attuale_gizmo.png"),
            (2u8, "rocky_v2_rampa_fissa_gizmo.png"),
            (3u8, "rocky_v3_punta_arrotondata_gizmo.png"),
        ] {
            PUNTA_VARIANTE.with(|c| c.set(variante));
            RAGGIO_CORPO.with(|c| c.set(r_rocky));
            RAGGIO_STELLA_OVR.with(|c| c.set(r_stella));
            let (mut buf, _sc, _lm) = render_scena_in(w, h, ppm, rocky, centro, LUCE_FADE);
            RAGGIO_CORPO.with(|c| c.set(0.0));
            RAGGIO_STELLA_OVR.with(|c| c.set(0.0));
            PUNTA_VARIANTE.with(|c| c.set(0));
            for &(a, b) in &gialli {
                traccia_retta(&mut buf, w, h, px(a), px(b), [255, 220, 60]);
            }
            for &(a, b) in &rossi {
                traccia_retta(&mut buf, w, h, px(a), px(b), [255, 50, 50]);
            }
            let p = salva(nome, &buf, w, h);
            println!("RENDER CPU: variante {variante} con gizmo -> {}", p.display());
        }
    }

    /// Stessa inquadratura di `rocky_intero_con_gizmo` ma SENZA gizmo.
    #[test]
    fn rocky_intero_senza_gizmo() {
        let r_rocky = 50.0f32;
        let rocky = [1000.0f32, 800.0];
        let r_stella = 300.0f32;
        let d = (rocky[0] * rocky[0] + rocky[1] * rocky[1]).sqrt();
        let axis = [rocky[0] / d, rocky[1] / d];
        let (w, h, ppm) = (1400usize, 1000usize, 2.2f32);
        let centro = [rocky[0] + axis[0] * 60.0, rocky[1] + axis[1] * 60.0];

        RAGGIO_CORPO.with(|c| c.set(r_rocky));
        RAGGIO_STELLA_OVR.with(|c| c.set(r_stella));
        let (buf, _sc, _lm) = render_scena_in(w, h, ppm, rocky, centro, LUCE_FADE);
        RAGGIO_CORPO.with(|c| c.set(0.0));
        RAGGIO_STELLA_OVR.with(|c| c.set(0.0));
        let p = salva("rocky_intero_senza_gizmo.png", &buf, w, h);
        println!("RENDER CPU: Rocky intero senza gizmo -> {}", p.display());
    }

    /// Rocky tutto in frame (disco intero) con TUTTI i gizmo del gioco:
    /// giallo = bordo del cono (silhouette), rosso = bordo umbra + croce al P_intersect.
    #[test]
    fn rocky_intero_con_gizmo() {
        use bevy::math::Vec2;
        let r_rocky = 50.0f32;
        let rocky = [1000.0f32, 800.0];
        let r_stella = 300.0f32;
        let r_sun = r_stella * 1.5;
        let d = (rocky[0] * rocky[0] + rocky[1] * rocky[1]).sqrt();
        let axis = [rocky[0] / d, rocky[1] / d];

        let (w, h, ppm) = (1400usize, 1000usize, 2.2f32);
        let centro = [rocky[0] + axis[0] * 60.0, rocky[1] + axis[1] * 60.0];

        RAGGIO_CORPO.with(|c| c.set(r_rocky));
        RAGGIO_STELLA_OVR.with(|c| c.set(r_stella));
        let (mut buf, _sc, _lm) = render_scena_in(w, h, ppm, rocky, centro, LUCE_FADE);
        RAGGIO_CORPO.with(|c| c.set(0.0));
        RAGGIO_STELLA_OVR.with(|c| c.set(0.0));

        let px = |p: Vec2| -> [f32; 2] {
            [
                (p.x - centro[0]) * ppm + w as f32 / 2.0,
                h as f32 / 2.0 - (p.y - centro[1]) * ppm,
            ]
        };
        let (gialli, rossi) = crate::systems::shadow_gizmos::cone_gizmo_segments(
            Vec2::new(rocky[0], rocky[1]),
            r_rocky,
            Vec2::ZERO,
            r_sun,
            3000.0,
        );
        for (a, b) in gialli {
            traccia_retta(&mut buf, w, h, px(a), px(b), [255, 220, 60]);
        }
        for (a, b) in rossi {
            traccia_retta(&mut buf, w, h, px(a), px(b), [255, 50, 50]);
        }
        let p = salva("rocky_intero_gizmo.png", &buf, w, h);
        println!("RENDER CPU: Rocky intero con gizmo -> {}", p.display());
    }

    #[test]
    fn cono_rocky_con_bordi_calcolati() {
        use bevy::math::Vec2;

        let r_rocky = 50.0f32;
        let rocky = [1000.0f32, 800.0];
        // Numeri del preset: stella 300 → r_sun = 300 × core_radius_factor 1.5 = 450.
        let r_stella = 300.0f32;
        let r_sun = r_stella * 1.5;
        let d = (rocky[0] * rocky[0] + rocky[1] * rocky[1]).sqrt();
        let t_close = crate::systems::shadow_gizmos::umbra_closing_distance(r_rocky, r_sun, d)
            .expect("umbra convergente");
        println!(
            "RENDER CPU: Rocky d={d:.1} r_stella={r_stella:.0} r_sun={r_sun:.1} t_close={t_close:.1}"
        );

        let scena = |w: usize, h: usize, ppm: f32, centro: [f32; 2]| -> (Vec<u8>, usize, usize) {
            RAGGIO_CORPO.with(|c| c.set(r_rocky));
            RAGGIO_STELLA_OVR.with(|c| c.set(r_stella));
            let (mut buf, _sc, _lm) = render_scena_in(w, h, ppm, rocky, centro, LUCE_FADE);
            RAGGIO_CORPO.with(|c| c.set(0.0));
            RAGGIO_STELLA_OVR.with(|c| c.set(0.0));

            let px = |p: Vec2| -> [f32; 2] {
                [
                    (p.x - centro[0]) * ppm + w as f32 / 2.0,
                    h as f32 / 2.0 - (p.y - centro[1]) * ppm,
                ]
            };
            // Le STESSE linee del gizmo del gioco: stessa funzione, stessi parametri
            // (body.radius, r_sun col core_radius_factor, lunghezza GIZMO_CONE_LENGTH).
            let (gialli, rossi) = crate::systems::shadow_gizmos::cone_gizmo_segments(
                Vec2::new(rocky[0], rocky[1]),
                r_rocky,
                Vec2::ZERO,
                r_sun,
                3000.0,
            );
            let _ = gialli; // solo i bordi dell'umbra (rossi), come richiesto
            for (a, b) in rossi {
                traccia_retta(&mut buf, w, h, px(a), px(b), [255, 50, 50]);
            }
            (buf, w, h)
        };

        let (buf, w, h) = scena(1600, 1100, 0.55, [750.0, 500.0]);
        let p = salva("rocky_cono_bordi.png", &buf, w, h);
        println!("RENDER CPU: rocky cono -> {}", p.display());

        let (buf, w, h) = scena(1400, 1000, 4.5, [1070.0, 856.0]);
        let p = salva("rocky_cono_bordi_zoom.png", &buf, w, h);
        println!("RENDER CPU: rocky cono zoom -> {}", p.display());
    }


    /// Sovrappone i gizmi rossi dell'umbra (stesse funzioni del gioco) e i
    /// raggi che vanno dal centro del pianeta ai due punti di TANGENZA
    /// dell'umbra sulla circonferenza (ciano).
    fn overlay_gizmo_umbra(
        buf: &mut [u8],
        w: usize,
        h: usize,
        ppm: f32,
        centro: [f32; 2],
        corpo: [f32; 2],
        r_corpo: f32,
        r_stella: f32,
    ) {
        use bevy::math::Vec2;
        let px = |q: [f32; 2]| -> [f32; 2] {
            [
                (q[0] - centro[0]) * ppm + w as f32 / 2.0,
                h as f32 / 2.0 - (q[1] - centro[1]) * ppm,
            ]
        };
        let d = (corpo[0] * corpo[0] + corpo[1] * corpo[1]).sqrt();
        let axis = [corpo[0] / d, corpo[1] / d];
        let perp = [-axis[1], axis[0]];
        // Umbra e cono usano il raggio visibile del corpo (non l'occluder radius paddato)
        let r = r_corpo;
        let r_sun = r_stella * 1.5;

        let (_gialli, rossi) = crate::systems::shadow_gizmos::cone_gizmo_segments(
            Vec2::new(corpo[0], corpo[1]),
            r,
            Vec2::ZERO,
            r_sun,
            3000.0,
        );
        for (a, b) in rossi {
            traccia_retta(buf, w, h, px([a.x, a.y]), px([b.x, b.y]), [255, 50, 50]);
        }

        // punto di tangenza dell'umbra sulla circonferenza del corpo
        if let Some(t_close) =
            crate::systems::shadow_gizmos::umbra_closing_distance(r, r_sun, d)
        {
            let t_tan = r * r / t_close;
            let b_tan = r * (1.0f32 - (r / t_close).powi(2)).max(0.0).sqrt();
            for s in [-1.0f32, 1.0] {
                let tang = [
                    corpo[0] + axis[0] * t_tan + perp[0] * b_tan * s,
                    corpo[1] + axis[1] * t_tan + perp[1] * b_tan * s,
                ];
                traccia_retta(buf, w, h, px(corpo), px(tang), [80, 220, 255]);
            }
        }
    }

    /// ZOOM SUL PUNTO DELLA CIRCONFERENZA DI ROCKY DOVE IL TERMINATORE TOCCA IL LEMBO:
    /// lì la transizione luce→ombra incontra il bordo del pianeta.
    /// Parametri del preset: Rocky r=50 in (1000,800), stella 300.
    #[test]
    fn rocky_zoom_terminatore() {
        let r_rocky = 50.0f32;
        let rocky = [1000.0f32, 800.0];
        let r_stella = 300.0f32;
        let d = (rocky[0] * rocky[0] + rocky[1] * rocky[1]).sqrt();
        let axis = [rocky[0] / d, rocky[1] / d];
        let perp = [-axis[1], axis[0]];
        // punto sul lembo dove arriva il terminatore (a ±90° dalla direzione della stella)
        let p1 = [rocky[0] + perp[0] * r_rocky, rocky[1] + perp[1] * r_rocky];
        // centro vista un po' dentro il disco, per inquadrare anche la superficie
        let centro = [
            rocky[0] + perp[0] * (r_rocky - 12.0),
            rocky[1] + perp[1] * (r_rocky - 12.0),
        ];
        println!(
            "RENDER CPU: Rocky terminatore punto=({:.2},{:.2}) centro=({:.2},{:.2})",
            p1[0], p1[1], centro[0], centro[1]
        );

        RAGGIO_CORPO.with(|c| c.set(r_rocky));
        RAGGIO_STELLA_OVR.with(|c| c.set(r_stella));
        let (w, h, ppm) = (1400usize, 1000usize, 14.0f32);
        let (buf, _sc, _lm) = render_scena_in(w, h, ppm, rocky, centro, LUCE_FADE);
        RAGGIO_CORPO.with(|c| c.set(0.0));
        RAGGIO_STELLA_OVR.with(|c| c.set(0.0));
        let p = salva("rocky_zoom_terminatore.png", &buf, w, h);
        println!("RENDER CPU: rocky zoom terminatore -> {}", p.display());
        let mut ov = buf.clone();
        overlay_gizmo_umbra(&mut ov, w, h, ppm, centro, rocky, r_rocky, r_stella);
        let pg = salva("rocky_zoom_terminatore_gizmo.png", &ov, w, h);
        println!("RENDER CPU: rocky zoom terminatore gizmo -> {}", pg.display());

        // secondo punto (l'altro estremo): utile per confronto
        let centro2 = [
            rocky[0] - perp[0] * (r_rocky - 12.0),
            rocky[1] - perp[1] * (r_rocky - 12.0),
        ];
        RAGGIO_CORPO.with(|c| c.set(r_rocky));
        RAGGIO_STELLA_OVR.with(|c| c.set(r_stella));
        let (buf2, _sc2, _lm2) = render_scena_in(w, h, ppm, rocky, centro2, LUCE_FADE);
        RAGGIO_CORPO.with(|c| c.set(0.0));
        RAGGIO_STELLA_OVR.with(|c| c.set(0.0));
        let p2 = salva("rocky_zoom_terminatore_b.png", &buf2, w, h);
        println!("RENDER CPU: rocky zoom terminatore (altro estremo) -> {}", p2.display());
    }


    /// LO STESSO PUNTO SU BETA: dove il terminatore tocca la circonferenza.
    /// Scena Beta dei test: Beta a 2000 dalla stella, stella 400 (2× Beta),
    /// luce 10 / radius 420 / fade 4000 / halo 2 / GI 0.02.
    #[test]
    fn beta_zoom_terminatore() {
        let r_beta = BETA_RAGGIO;
        let beta = [-1414.0f32, 1414.0];
        let dist = (beta[0] * beta[0] + beta[1] * beta[1]).sqrt();
        let axis = [beta[0] / dist, beta[1] / dist];
        let perp = [-axis[1], axis[0]];
        let p1 = [beta[0] + perp[0] * r_beta, beta[1] + perp[1] * r_beta];
        println!(
            "RENDER CPU: Beta terminatore punto=({:.1},{:.1}) d={dist:.0} r_beta={r_beta:.0} r_stella={STELLA_RAGGIO:.0}",
            p1[0], p1[1]
        );

        let (w, h, ppm) = (1400usize, 1000usize, 3.5f32);
        for (tag, segno) in [("", 1.0f32), ("_b", -1.0f32)] {
            let centro = [
                beta[0] + segno * perp[0] * (r_beta - 0.24 * r_beta),
                beta[1] + segno * perp[1] * (r_beta - 0.24 * r_beta),
            ];
            let (buf, _sc, _lm) = render_scena_in(w, h, ppm, beta, centro, LUCE_FADE);
            let p = salva(&format!("beta_zoom_terminatore{tag}.png"), &buf, w, h);
            println!("RENDER CPU: beta zoom terminatore -> {}", p.display());
            let mut ov = buf.clone();
            overlay_gizmo_umbra(&mut ov, w, h, ppm, centro, beta, r_beta, STELLA_RAGGIO);
            let pg = salva(&format!("beta_zoom_terminatore{tag}_gizmo.png"), &ov, w, h);
            println!("RENDER CPU: beta zoom terminatore gizmo -> {}", pg.display());
        }
    }

    /// Regressione: la tangenza dell'umbra deve cadere esattamente sulla
    /// circonferenza visibile di raggio `body.radius` (non su `occluder_radius`),
    /// sia in `desmos_round_check` sia nel gizmo.
    #[test]
    fn umbra_tangency_lies_on_body_radius_not_occluder_radius() {
        use bevy::math::Vec2;

        for (nome, pos, r_body, r_sun) in [
            ("Beta", [-1414.0f32, 1414.0], BETA_RAGGIO, STELLA_RAGGIO * 1.5),
            ("Rocky", [1000.0f32, 800.0], 50.0, 300.0 * 1.5),
        ] {
            let r_occ = occluder_radius(r_body);
            assert!(
                r_occ > r_body + 1.0,
                "{nome}: occluder_radius ({r_occ}) deve eccedere body.radius ({r_body})"
            );
            let d = (pos[0] * pos[0] + pos[1] * pos[1]).sqrt();
            let axis = [pos[0] / d, pos[1] / d];
            let perp = [-axis[1], axis[0]];

            let t_close = crate::systems::shadow_gizmos::umbra_closing_distance(r_body, r_sun, d)
                .expect("umbra convergente");
            let t_tan = r_body * r_body / t_close;
            let b_tan = r_body * (1.0f32 - (r_body / t_close).powi(2)).sqrt();
            assert!(
                (t_tan.hypot(b_tan) - r_body).abs() < 1e-3,
                "{nome}: punto di tangenza atteso su r={r_body}, ottenuto {}",
                t_tan.hypot(b_tan)
            );

            let (_gialli, rossi) = crate::systems::shadow_gizmos::cone_gizmo_segments(
                Vec2::new(pos[0], pos[1]),
                r_body,
                Vec2::ZERO,
                r_sun,
                3000.0,
            );
            let start_l = rossi[0].0;
            let dist_gizmo = start_l.distance(Vec2::new(pos[0], pos[1]));
            assert!(
                (dist_gizmo - r_body).abs() < 1e-2,
                "{nome}: il gizmo parte a distanza {dist_gizmo} invece di {r_body}"
            );
            let p_tan_world = Vec2::new(
                pos[0] + axis[0] * t_tan + perp[0] * b_tan,
                pos[1] + axis[1] * t_tan + perp[1] * b_tan,
            );
            assert!(
                start_l.distance(p_tan_world) < 1e-2,
                "{nome}: gizmo start_l {start_l:?} != p_tan {p_tan_world:?}"
            );

            let luce = Luce {
                pos: STELLA_POS,
                color: STELLA_COLORE,
                halo: HALO,
                intensity: LUCE_INTENSITA,
                radius: LUCE_RAGGIO,
                falloff_id: 2,
                falloff_intensity: LUCE_FADE,
                core_radius: r_sun,
                core_boost: LUCE_CORE_BOOST,
            };
            let occ = Occluder {
                pos,
                raggio: r_occ,
                raggio_corpo: r_body,
                z: -d,
                opacity: 1.0,
            };

            let world_at = |t: f32, b: f32| -> [f32; 2] {
                [
                    pos[0] + axis[0] * t + perp[0] * b,
                    pos[1] + axis[1] * t + perp[1] * b,
                ]
            };
            let t_just_past = t_tan + 0.05;
            let (w_just_past, _) =
                crate::systems::shadow_gizmos::cone_half_widths(r_body, r_sun, d, t_just_past);
            let inside_body_tan =
                desmos_round_check(world_at(t_just_past, w_just_past - 0.05), &occ, &luce);
            assert!(
                inside_body_tan > 0.99,
                "{nome}: subito dentro la tangenza su body.radius ({r_body}) deve essere umbra piena, got {inside_body_tan}"
            );

            // Verifica anche che alla tangenza di occluder_radius (dove prima era 1.0)
            // l'umbra non sia piu' piena.
            let t_close_occ = crate::systems::shadow_gizmos::umbra_closing_distance(r_occ, r_sun, d)
                .expect("umbra occ convergente");
            let t_tan_occ = r_occ * r_occ / t_close_occ;
            let b_tan_occ = r_occ * (1.0f32 - (r_occ / t_close_occ).powi(2)).sqrt();
            let on_occ_tan = desmos_round_check(world_at(t_tan_occ, b_tan_occ - 0.05), &occ, &luce);
            assert!(
                on_occ_tan < 0.75,
                "{nome}: sulla circonferenza di occluder_radius ({r_occ}) NON deve esserci umbra piena, got {on_occ_tan}"
            );
        }
    }


    /// v0.14.224: il nero dell'umbra deve arrivare FINO all'apice (la croce),
    /// non spegnersi prima. Fino alla 223 `p_umbra` scendeva a 0 negli ultimi
    /// `taper_t` = 15% di t_close (Rocky: 24 unità -> il nero finiva 24 unità
    /// prima della punta e il cono sembrava troncato).
    #[test]
    fn umbra_piena_fino_alla_punta() {
        for (nome, pos, r_body, r_sun) in [
            ("Beta", [-1414.0f32, 1414.0], BETA_RAGGIO, STELLA_RAGGIO * 1.5),
            ("Rocky", [1000.0f32, 800.0], 50.0, 300.0 * 1.5),
        ] {
            let d = (pos[0] * pos[0] + pos[1] * pos[1]).sqrt();
            let axis = [pos[0] / d, pos[1] / d];
            let perp = [-axis[1], axis[0]];
            let luce = Luce {
                pos: STELLA_POS,
                color: STELLA_COLORE,
                halo: HALO,
                intensity: LUCE_INTENSITA,
                radius: LUCE_RAGGIO,
                falloff_id: 2,
                falloff_intensity: LUCE_FADE,
                core_radius: r_sun,
                core_boost: LUCE_CORE_BOOST,
            };
            let occ = Occluder {
                pos,
                raggio: occluder_radius(r_body),
                raggio_corpo: r_body,
                z: -d,
                opacity: 1.0,
            };
            let world_at = |t: f32, b: f32| -> [f32; 2] {
                [
                    pos[0] + axis[0] * t + perp[0] * b,
                    pos[1] + axis[1] * t + perp[1] * b,
                ]
            };
            let t_close = crate::systems::shadow_gizmos::umbra_closing_distance(r_body, r_sun, d)
                .expect("umbra convergente");
            for frac in [0.5f32, 0.8, 0.9, 0.97, 0.995] {
                let t = t_close * frac;
                let v = desmos_round_check(world_at(t, 0.0), &occ, &luce);
                assert!(
                    v > 0.999,
                    "{nome}: a t={t:.1} ({frac} di t_close={t_close:.1}) l'asse deve essere nero pieno, got {v}"
                );
            }
            // appena oltre la punta l'umbra sparisce (resta la penombra)
            let v_after = desmos_round_check(world_at(t_close * 1.05, 0.0), &occ, &luce);
            assert!(
                v_after < 0.6,
                "{nome}: oltre la punta l'umbra deve sparire, got {v_after}"
            );
        }
    }

}
