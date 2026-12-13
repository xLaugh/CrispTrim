//! Petits sons entre les mots : respirations, clics de salive, bruits de bouche. La transcription dit
//! où sont les mots ; on examine le son autour.
//!
//! Réglé sur 7 enregistrements coupés à la main par l'auteur :
//! - un son qui prolonge un mot est de la parole (« neuf », « très », « net », « passe » : la
//!   transcription s'arrête souvent avant le « f », le « s » ou le « t » final) ;
//! - un son isolé, sans mot dessus, est une respiration ou un bruit, même très court ou grave ;
//! - exception : un son isolé fort et voisé est un mot oublié par la transcription.

use super::intervals::Interval;
use super::silence::FRAME;
use super::transcribe::Word;

/// Mesures par tranche de 10 ms (fenêtre de 25 ms).
#[derive(Clone, Debug, Default)]
pub struct VoiceFrames {
    /// Taux de passages par zéro (0..1) : élevé pour un souffle.
    pub zcr: Vec<f32>,
    /// Voisement (0..1) : autocorrélation maximale pour une note de 80 à 400 Hz.
    pub voicing: Vec<f32>,
}

/// Sons trouvés autour des mots, en secondes.
#[derive(Clone, Debug, Default)]
pub struct Sounds {
    /// Respirations et bruits de bouche, à couper ou atténuer.
    pub noises: Vec<Interval>,
    /// Fins de mots au-delà de la transcription : à garder, trou compris.
    pub tails: Vec<Interval>,
}

const MIN_ZCR: f32 = 0.18;
const MAX_VOICING: f32 = 0.45;
const MAX_PEAK_DB: f32 = -33.0;
const MIN_FRAMES: usize = 5; // 50 ms
const MAX_LEN: f64 = 1.0;
/// Marge coupée autour d'un bruit.
const GUARD: f64 = 0.03;
/// Deux sons séparés de 20 ms au plus n'en font qu'un.
const JOIN: usize = 2;
/// Fin de mot détachée (« net », « texte » : le « t » claque après un court silence).
const TAIL_GAP: f64 = 0.15;
/// Durée protégée après un mot quand le son continue sans coupure.
const TAIL_LEN: f64 = 0.25;

/// Mesures de voix et de souffle d'un signal (16 kHz attendu).
pub fn voice_frames(audio: &[f32], sr: u32) -> VoiceFrames {
    let hop = ((sr as f64 * FRAME) as usize).max(1);
    let win = hop * 5 / 2;
    let n = audio.len() / hop;
    // voisement calculé à mi-fréquence (8 kHz) : 4 fois moins de calcul, même résultat pour 80-400 Hz
    let half: Vec<f32> = audio.iter().step_by(2).copied().collect();
    let (hwin, lag_min, lag_max) = (win / 2, (sr as usize / 2) / 400, (sr as usize / 2) / 80);
    let mut zcr = Vec::with_capacity(n);
    let mut voicing = Vec::with_capacity(n);
    for i in 0..n {
        let s = i * hop;
        let seg = &audio[s..(s + win).min(audio.len())];
        let z = if seg.len() > 1 {
            seg.windows(2).filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0)).count() as f32 / (seg.len() - 1) as f32
        } else {
            0.0
        };
        zcr.push(z);
        let hs = s / 2;
        let x = &half[hs.min(half.len())..(hs + hwin).min(half.len())];
        let mut best = 0f32;
        if x.len() > lag_max + 8 {
            let mean = x.iter().sum::<f32>() / x.len() as f32;
            let x: Vec<f32> = x.iter().map(|v| v - mean).collect();
            for lag in lag_min..=lag_max {
                let (u, v) = (&x[..x.len() - lag], &x[lag..]);
                let (mut uv, mut uu, mut vv) = (0f32, 0f32, 0f32);
                for k in 0..u.len() {
                    uv += u[k] * v[k];
                    uu += u[k] * u[k];
                    vv += v[k] * v[k];
                }
                let r = uv / ((uu * vv).sqrt() + 1e-12);
                best = best.max(r);
            }
        }
        voicing.push(best);
    }
    VoiceFrames { zcr, voicing }
}

/// Passages plus forts que `thr`, en tranches [début, fin).
fn runs(db: &[f32], thr: f64) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (i, &d) in db.iter().enumerate() {
        if d as f64 <= thr {
            continue;
        }
        match out.last_mut() {
            Some(last) if i - last.1 <= JOIN => last.1 = i + 1,
            _ => out.push((i, i + 1)),
        }
    }
    out
}

/// Niveau de la voix : 95e centile des tranches situées sur les mots.
fn voice_level(db: &[f32], words: &[Word]) -> f32 {
    let mut v: Vec<f32> = words
        .iter()
        .flat_map(|w| {
            let a = ((w.start / FRAME).max(0.0) as usize).min(db.len());
            let b = ((w.end / FRAME).max(0.0) as usize).clamp(a, db.len());
            db[a..b].iter().copied()
        })
        .collect();
    if v.is_empty() {
        return -20.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v[(v.len() - 1) * 95 / 100]
}

/// Bruits entre les mots et vraies fins de mots. `thr` : seuil de silence (dBFS).
pub fn detect(db: &[f32], vf: &VoiceFrames, words: &[Word], thr: f64) -> Sounds {
    let n = db.len().min(vf.zcr.len()).min(vf.voicing.len());
    let mut out = Sounds::default();
    if words.is_empty() {
        return out;
    }
    let db = &db[..n];
    let level = voice_level(db, words);
    let mean = |v: &[f32], a: usize, b: usize| v[a..b].iter().sum::<f32>() / (b - a).max(1) as f32;
    let peak = |a: usize, b: usize| db[a..b].iter().cloned().fold(f32::MIN, f32::max);
    let all = runs(db, thr);

    // 1) un son est de la parole s'il porte un mot
    let spoken: Vec<bool> = all
        .iter()
        .map(|&(a, b)| {
            let (s, e) = (a as f64 * FRAME, b as f64 * FRAME);
            let over: f64 = words.iter().map(|w| (e.min(w.end) - s.max(w.start)).max(0.0)).sum();
            over >= 0.5 * (e - s) || over >= 0.06
        })
        .collect();

    for (k, &(a, b)) in all.iter().enumerate() {
        let (s, e) = (a as f64 * FRAME, b as f64 * FRAME);
        if spoken[k] {
            inner_breaths(db, vf, words, a, b, &mut out);
            continue;
        }
        let len = e - s;
        // fin de mot détachée, juste après la parole
        let prev_run = k.checked_sub(1).filter(|&p| spoken[p]).map(|p| all[p].1 as f64 * FRAME);
        let prev_word = words.iter().filter(|w| w.end <= s + 0.02).map(|w| w.end).fold(f64::MIN, f64::max);
        if let Some(pe) = prev_run {
            if s - pe <= TAIL_GAP && s - prev_word <= TAIL_GAP && len <= TAIL_LEN {
                out.tails.push((pe, e));
                continue;
            }
        }
        // attaque du mot suivant, collée à lui
        let next_run = all.get(k + 1).filter(|_| spoken[k + 1]).map(|r| r.0);
        let next_word = words.iter().filter(|w| w.start >= e - 0.02).map(|w| w.start).fold(f64::MAX, f64::min);
        if next_run.is_some_and(|r| r - b <= JOIN + 1) && next_word - e <= 0.035 && len <= 0.15 {
            continue;
        }
        // mot que la transcription a manqué : fort et voisé
        let (pk, v) = (peak(a, b), mean(&vf.voicing, a, b));
        if (len >= 0.1 && pk >= level - 12.0 && v >= 0.75) || (len >= 0.4 && pk >= level - 20.0 && v >= 0.6) || (len > MAX_LEN && pk >= level - 15.0) {
            continue;
        }
        // la marge ne mord pas sur la parole voisine
        let lo = prev_run.unwrap_or(0.0);
        let hi = next_run.map(|r| r as f64 * FRAME).unwrap_or(n as f64 * FRAME);
        out.noises.push(((s - GUARD).max(lo), (e + GUARD).min(hi)));
    }
    out
}

/// Mot qui finit par une voyelle prononcée (« et », « ça », « oui ») : pas de consonne soufflée à
/// protéger derrière. Dans le doute (« est », « parler », « son »…), faux.
fn ends_with_vowel(word: &str) -> bool {
    let w = super::fillers::normalize(word);
    w == "et" || w.ends_with("ez") || w.ends_with(['a', 'à', 'â', 'é', 'è', 'ê', 'i', 'î', 'o', 'ô', 'u', 'ù', 'û', 'y'])
}

/// Respiration collée à la parole (enregistrement sans silence net) : souffle sans note de voix,
/// faible, dans un trou entre deux mots. Le début du trou est la fin du mot : protégé.
fn inner_breaths(db: &[f32], vf: &VoiceFrames, words: &[Word], a: usize, b: usize, out: &mut Sounds) {
    let mean = |v: &[f32], a: usize, b: usize| v[a..b].iter().sum::<f32>() / (b - a).max(1) as f32;
    let fr = |t: f64| ((t / FRAME).round().max(0.0) as usize).clamp(a, b);
    let last = &words[words.len() - 1];
    let mut bounds: Vec<(usize, usize, bool)> = words.windows(2).map(|p| (fr(p[0].end), fr(p[1].start), ends_with_vowel(&p[0].word))).collect();
    bounds.push((fr(last.end), b, ends_with_vowel(&last.word)));
    bounds.push((a, fr(words[0].start), false));
    for (g0, g1, vowel) in bounds {
        if g1 < g0 + MIN_FRAMES {
            continue;
        }
        let mut i = g0;
        // après une voyelle, un souffle d'au moins 120 ms n'est pas la fin du mot
        let breath_now = vowel && g1 - g0 >= 12 && is_breath(db, vf, g0, g1);
        if g0 > a && !breath_now {
            // fin du mot : jusqu'au creux qui suit, TAIL_LEN au plus
            let max = (g0 + (TAIL_LEN / FRAME) as usize).min(g1);
            let dip = (g0..max).min_by(|&x, &y| db[x].partial_cmp(&db[y]).unwrap_or(std::cmp::Ordering::Equal)).unwrap_or(g0);
            let after = db[dip..g1].iter().cloned().fold(f32::MIN, f32::max);
            // trou court : liaison ou attaque du mot suivant (« dix utilisent »), pas une respiration
            i = if g1 - g0 >= 30 && after >= db[dip] + 8.0 { dip } else { max };
            if i > g0 && mean(&vf.voicing, g0, i) <= 0.6 {
                out.tails.push((g0 as f64 * FRAME, i as f64 * FRAME));
            }
        }
        let end = g1.saturating_sub((GUARD / FRAME) as usize);
        if end < i + MIN_FRAMES || (end - i) as f64 * FRAME > MAX_LEN {
            continue;
        }
        if is_breath(db, vf, i, end) {
            out.noises.push((i as f64 * FRAME, end as f64 * FRAME));
        }
    }
}

/// Souffle : beaucoup de passages par zéro, pas de note de voix, faible.
fn is_breath(db: &[f32], vf: &VoiceFrames, a: usize, b: usize) -> bool {
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len().max(1) as f32;
    mean(&vf.zcr[a..b]) >= MIN_ZCR && mean(&vf.voicing[a..b]) <= MAX_VOICING && db[a..b].iter().all(|&d| d <= MAX_PEAK_DB)
}

/// Niveaux sans les bruits et avec les fins de mots entières : sert à trouver les silences.
pub fn clean_db(db: &[f32], sounds: &Sounds, thr: f64) -> Vec<f32> {
    let mut out = db.to_vec();
    let span = |(s, e): Interval| {
        let a = ((s / FRAME).round().max(0.0) as usize).min(db.len());
        (a, ((e / FRAME).round().max(0.0) as usize).clamp(a, db.len()))
    };
    for &x in &sounds.noises {
        let (a, b) = span(x);
        out[a..b].iter_mut().for_each(|d| *d = d.min(thr as f32 - 20.0));
    }
    for &x in &sounds.tails {
        let (a, b) = span(x);
        out[a..b].iter_mut().for_each(|d| *d = d.max(thr as f32 + 1.0));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::silence::frame_db;

    fn noise(n: usize, amp: f32, seed: &mut u64) -> Vec<f32> {
        (0..n)
            .map(|_| {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 7;
                *seed ^= *seed << 17;
                ((*seed % 2000) as f32 / 1000.0 - 1.0) * amp
            })
            .collect()
    }

    /// mot (voix 150 Hz) · respiration (souffle) · mot · silence · mot (voix)
    fn sample() -> (Vec<f32>, Vec<Word>) {
        let sr = 16000.0;
        let mut seed = 7u64;
        let voice = |n: usize| (0..n).map(|i| 0.3 * (2.0 * std::f32::consts::PI * 150.0 * i as f32 / sr).sin()).collect::<Vec<_>>();
        let mut a = Vec::new();
        a.extend(voice(8000)); // 0,0 – 0,5 mot
        a.extend(vec![0.0; 800]); // 0,5 – 0,55 creux
        a.extend(noise(4000, 0.004, &mut seed)); // 0,55 – 0,8 respiration (≈ −50 dB)
        a.extend(voice(8000)); // 0,8 – 1,3 mot
        a.extend(vec![0.0; 4800]); // 1,3 – 1,6 silence
        a.extend(voice(8000)); // 1,6 – 2,1 mot
        let w = |t: &str, s: f64, e: f64| Word { word: t.into(), start: s, end: e };
        (a, vec![w("un", 0.0, 0.5), w("deux", 0.8, 1.3), w("trois", 1.6, 2.1)])
    }

    #[test]
    fn voice_and_breath_measures() {
        let (a, _) = sample();
        let vf = voice_frames(&a, 16000);
        let avg = |v: &[f32], a: usize, b: usize| v[a..b].iter().sum::<f32>() / (b - a) as f32;
        assert!(avg(&vf.voicing, 10, 40) > 0.9, "voix");
        assert!(avg(&vf.voicing, 57, 75) < 0.45, "souffle sans voix");
        assert!(avg(&vf.zcr, 57, 75) > 0.3 && avg(&vf.zcr, 10, 40) < 0.05);
    }

    #[test]
    fn breath_found_silence_ignored() {
        let (a, words) = sample();
        let db = frame_db(&a, 16000);
        let found = detect(&db, &voice_frames(&a, 16000), &words, -60.0).noises;
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].0 >= 0.5 && found[0].0 < 0.56 && found[0].1 > 0.74 && found[0].1 <= 0.8, "{found:?}");
    }

    #[test]
    fn loud_unvoiced_is_kept() {
        // souffle fort (consonne « ch » non transcrite) : gardé
        let (mut a, words) = sample();
        let mut seed = 3u64;
        let loud = noise(4800, 0.2, &mut seed);
        a[8000..12800].copy_from_slice(&loud);
        let db = frame_db(&a, 16000);
        assert!(detect(&db, &voice_frames(&a, 16000), &words, -60.0).noises.is_empty());
    }

    #[test]
    fn word_tail_is_kept() {
        // « passe » : la transcription s'arrête à 0,5 s, le « s » continue 0,2 s
        let (mut a, words) = sample();
        let mut seed = 5u64;
        a[8000..12800].fill(0.0);
        let s = noise(3200, 0.012, &mut seed);
        a[8000..11200].copy_from_slice(&s);
        let db = frame_db(&a, 16000);
        let r = detect(&db, &voice_frames(&a, 16000), &words, -60.0);
        assert!(r.noises.is_empty(), "{r:?}");
        assert!(r.tails.iter().any(|t| t.1 > 0.68), "{r:?}");
    }

    #[test]
    fn isolated_click_is_noise() {
        // clic de 20 ms au milieu du silence 1,3 – 1,6 s
        let (mut a, words) = sample();
        let mut seed = 9u64;
        let c = noise(320, 0.05, &mut seed);
        a[24000..24320].copy_from_slice(&c);
        let db = frame_db(&a, 16000);
        let r = detect(&db, &voice_frames(&a, 16000), &words, -60.0);
        assert!(r.noises.iter().any(|x| x.0 < 1.5 && x.1 > 1.52), "{r:?}");
        let clean = clean_db(&db, &r, -60.0);
        assert!(clean[131..159].iter().all(|&d| d < -60.0));
    }
}
