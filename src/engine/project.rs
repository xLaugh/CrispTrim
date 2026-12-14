//! Montage audio à plusieurs pistes : des morceaux de fichiers posés sur une timeline.
//! Rien n'est modifié dans les fichiers d'origine ; chaque opération travaille sur la liste des morceaux.

use super::export::AudioFormat;
use super::media::{probe, tool};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

const EPS: f64 = 1e-6;
/// Durée minimale d'un morceau.
pub const MIN_LEN: f64 = 0.01;
/// Fondu aux bords d'un morceau, pour éviter les claquements.
const EDGE: f64 = 0.004;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Clip {
    pub id: u64,
    /// Numéro du fichier source.
    pub src: usize,
    /// Début dans la source, durée, et position sur la timeline (secondes).
    pub from: f64,
    pub len: f64,
    pub at: f64,
    /// Volume en dB.
    #[serde(default)]
    pub gain: f64,
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
}

impl Clip {
    pub fn new(src: usize, from: f64, len: f64, at: f64) -> Clip {
        Clip { id: 0, src, from, len, at, gain: 0.0, fade_in: 0.0, fade_out: 0.0 }
    }

    pub fn end(&self) -> f64 {
        self.at + self.len
    }

    /// Partie du morceau entre `a` et `b` (timeline). Un fondu reste du côté qui n'est pas coupé.
    fn part(&self, a: f64, b: f64) -> Option<Clip> {
        let (s, e) = (a.max(self.at), b.min(self.end()));
        if e - s < EPS {
            return None;
        }
        let mut c = self.clone();
        c.from += s - self.at;
        c.at = s;
        c.len = e - s;
        c.fade_in = if s > self.at + EPS { 0.0 } else { c.fade_in.min(c.len) };
        c.fade_out = if e < self.end() - EPS { 0.0 } else { c.fade_out.min(c.len) };
        Some(c)
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Track {
    /// Triés par position, sans chevauchement.
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub mute: bool,
}

impl Track {
    pub fn end(&self) -> f64 {
        self.clips.last().map(|c| c.end()).unwrap_or(0.0)
    }

    fn sort(&mut self) {
        self.clips.sort_by(|a, b| a.at.partial_cmp(&b.at).unwrap_or(std::cmp::Ordering::Equal));
    }
}

/// Morceaux copiés : une liste par piste, positions comptées depuis le début de la sélection.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Copied {
    pub tracks: Vec<Vec<Clip>>,
    pub len: f64,
}

impl Copied {
    pub fn is_empty(&self) -> bool {
        self.tracks.iter().all(|t| t.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Doc {
    pub tracks: Vec<Track>,
    next_id: u64,
}

impl Default for Doc {
    fn default() -> Self {
        Doc { tracks: vec![Track::default()], next_id: 1 }
    }
}

impl Doc {
    pub fn is_empty(&self) -> bool {
        self.tracks.iter().all(|t| t.clips.is_empty())
    }

    pub fn duration(&self) -> f64 {
        self.tracks.iter().map(|t| t.end()).fold(0.0, f64::max)
    }

    pub fn find(&self, id: u64) -> Option<(usize, &Clip)> {
        self.tracks.iter().enumerate().find_map(|(i, t)| t.clips.iter().find(|c| c.id == id).map(|c| (i, c)))
    }

    pub fn clip_mut(&mut self, id: u64) -> Option<&mut Clip> {
        self.tracks.iter_mut().flat_map(|t| t.clips.iter_mut()).find(|c| c.id == id)
    }

    pub fn clip_at(&self, track: usize, t: f64) -> Option<&Clip> {
        self.tracks.get(track)?.clips.iter().find(|c| t >= c.at && t < c.end())
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Ajoute un morceau tel quel (la place doit être libre). Renvoie son numéro.
    pub fn add(&mut self, track: usize, mut c: Clip) -> u64 {
        while self.tracks.len() <= track {
            self.tracks.push(Track::default());
        }
        c.id = self.id();
        let id = c.id;
        self.tracks[track].clips.push(c);
        self.tracks[track].sort();
        id
    }

    /// Coupe en deux le morceau sous `t`.
    pub fn split(&mut self, track: usize, t: f64) -> bool {
        let Some(tr) = self.tracks.get(track) else { return false };
        let Some(i) = tr.clips.iter().position(|c| t > c.at + EPS && t < c.end() - EPS) else { return false };
        let c = tr.clips[i].clone();
        let (Some(a), Some(mut b)) = (c.part(c.at, t), c.part(t, c.end())) else { return false };
        b.id = self.id();
        let clips = &mut self.tracks[track].clips;
        clips[i] = a;
        clips.insert(i + 1, b);
        true
    }

    /// Enlève `[a, b)` sur ces pistes. `close` : la suite se rapproche ; sinon un silence reste à la place.
    pub fn remove(&mut self, tracks: std::ops::RangeInclusive<usize>, a: f64, b: f64, close: bool) {
        for i in tracks {
            self.split(i, a);
            self.split(i, b);
            let Some(t) = self.tracks.get_mut(i) else { continue };
            t.clips.retain(|c| c.end() <= a + EPS || c.at >= b - EPS);
            if close {
                t.clips.iter_mut().filter(|c| c.at >= b - EPS).for_each(|c| c.at -= b - a);
            }
        }
    }

    pub fn copy(&self, tracks: std::ops::RangeInclusive<usize>, a: f64, b: f64) -> Copied {
        let part = |t: &Track| {
            t.clips
                .iter()
                .filter_map(|c| c.part(a, b))
                .map(|mut c| {
                    c.at -= a;
                    c
                })
                .collect()
        };
        Copied { tracks: tracks.filter_map(|i| self.tracks.get(i)).map(part).collect(), len: b - a }
    }

    /// Insère les morceaux copiés à `t` ; ce qui suit sur ces pistes est repoussé.
    pub fn insert(&mut self, track: usize, t: f64, what: &Copied) {
        for (k, clips) in what.tracks.iter().enumerate() {
            let i = track + k;
            while self.tracks.len() <= i {
                self.tracks.push(Track::default());
            }
            self.split(i, t);
            self.tracks[i].clips.iter_mut().filter(|c| c.at >= t - EPS).for_each(|c| c.at += what.len);
            for c in clips {
                let mut c = c.clone();
                c.at += t;
                self.add(i, c);
            }
        }
    }

    /// Position libre la plus proche de `want` pour un morceau de durée `len`, sans compter `skip`.
    pub fn free_spot(&self, track: usize, skip: u64, len: f64, want: f64) -> f64 {
        let want = want.max(0.0);
        let mut best = f64::MAX;
        let mut lo = 0.0;
        let none = Vec::new();
        let clips = self.tracks.get(track).map(|t| &t.clips).unwrap_or(&none);
        let gaps = clips.iter().filter(|c| c.id != skip).map(|c| (c.at, c.end())).chain([(f64::INFINITY, 0.0)]);
        for (at, end) in gaps {
            if at - lo >= len - EPS {
                let spot = want.clamp(lo, (at - len).max(lo));
                if (spot - want).abs() < (best - want).abs() {
                    best = spot;
                }
            }
            lo = end;
        }
        best
    }

    /// Déplace un morceau ; s'il n'y a pas la place, il se pose au plus près.
    pub fn move_to(&mut self, id: u64, track: usize, want: f64) {
        let Some((from, c)) = self.find(id) else { return };
        let mut c = c.clone();
        while self.tracks.len() <= track {
            self.tracks.push(Track::default());
        }
        c.at = self.free_spot(track, id, c.len, want);
        self.tracks[from].clips.retain(|x| x.id != id);
        self.tracks[track].clips.push(c);
        self.tracks[track].sort();
    }

    /// Tire un bord du morceau jusqu'à `t`, dans la limite de la source et des voisins.
    pub fn trim(&mut self, id: u64, start: bool, t: f64, src_len: f64) {
        let Some((i, c)) = self.find(id) else { return };
        let c = c.clone();
        let others = self.tracks[i].clips.iter().filter(|x| x.id != id);
        let mut n = c.clone();
        if start {
            let wall = others.filter(|x| x.at < c.at).map(|x| x.end()).fold(0.0, f64::max);
            let lo = wall.max(c.at - c.from);
            n.at = t.max(lo).min(c.end() - MIN_LEN);
            n.from = c.from + n.at - c.at;
            n.len = c.end() - n.at;
        } else {
            let wall = others.filter(|x| x.at > c.at).map(|x| x.at).fold(f64::INFINITY, f64::min);
            let hi = wall.min(c.at + src_len - c.from);
            n.len = t.min(hi).max(c.at + MIN_LEN) - c.at;
        }
        n.fade_in = n.fade_in.min(n.len);
        n.fade_out = n.fade_out.min(n.len);
        *self.clip_mut(id).unwrap() = n;
    }

    /// Rapproche tous les morceaux d'une piste, sans trou.
    pub fn close_gaps(&mut self, track: usize) {
        let mut t = 0.0;
        for c in self.tracks.get_mut(track).map(|t| t.clips.iter_mut()).into_iter().flatten() {
            c.at = t;
            t = c.end();
        }
    }

    /// Morceaux à jouer, en échantillons, avec leurs fondus.
    pub fn flat(&self, rate: u32) -> Vec<Flat> {
        let r = rate as f64;
        let s = |t: f64| (t * r).round().max(0.0) as u64;
        let mut out = Vec::new();
        for t in self.tracks.iter().filter(|t| !t.mute) {
            for (i, c) in t.clips.iter().enumerate() {
                // deux moitiés restées côte à côte s'enchaînent sans fondu
                let joined = |a: &Clip, b: &Clip| a.src == b.src && (a.end() - b.at).abs() < 1e-4 && (a.from + a.len - b.from).abs() < 1e-4;
                let before = i > 0 && joined(&t.clips[i - 1], c);
                let after = t.clips.get(i + 1).is_some_and(|n| joined(c, n));
                let edge = EDGE.min(c.len / 2.0);
                let fade_in = if before && c.fade_in == 0.0 { 0.0 } else { c.fade_in.max(edge) };
                let fade_out = if after && c.fade_out == 0.0 { 0.0 } else { c.fade_out.max(edge) };
                let at = s(c.at);
                out.push(Flat {
                    src: c.src,
                    from: s(c.from),
                    at,
                    len: s(c.end()).saturating_sub(at),
                    gain: 10f32.powf(c.gain as f32 / 20.0),
                    fade_in: s(fade_in),
                    fade_out: s(fade_out),
                });
            }
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flat {
    pub src: usize,
    pub from: u64,
    pub at: u64,
    pub len: u64,
    pub gain: f32,
    pub fade_in: u64,
    pub fade_out: u64,
}

impl Flat {
    /// Volume à l'échantillon `i` du morceau.
    pub fn gain_at(&self, i: u64) -> f32 {
        let mut g = self.gain;
        if i < self.fade_in {
            g *= i as f32 / self.fade_in as f32;
        }
        let left = self.len.saturating_sub(i + 1);
        if left < self.fade_out {
            g *= left as f32 / self.fade_out as f32;
        }
        g
    }

    /// Ajoute à `out` (entrelacé) la part de ce morceau située dans `[pos, pos + n)`.
    /// `get(i, k)` lit l'échantillon `i` de la source, canal `k`.
    pub fn mix(&self, pos: u64, n: usize, ch: usize, out: &mut [f32], get: impl Fn(u64, usize) -> f32) {
        let (a, b) = (self.at.max(pos), (self.at + self.len).min(pos + n as u64));
        for t in a..b.max(a) {
            let i = t - self.at;
            let g = self.gain_at(i);
            let o = (t - pos) as usize * ch;
            for k in 0..ch {
                out[o + k] += get(self.from + i, k) * g;
            }
        }
    }
}

/// Rendu du montage depuis les fichiers d'origine. `fmt` absent : WAV 24 bits.
pub fn render(doc: &Doc, sources: &[PathBuf], out: &Path, fmt: Option<AudioFormat>) -> Result<(), String> {
    let used: Vec<usize> = {
        let mut v: Vec<usize> = doc.tracks.iter().filter(|t| !t.mute).flat_map(|t| t.clips.iter().map(|c| c.src)).collect();
        v.sort();
        v.dedup();
        v
    };
    if used.is_empty() {
        return Err("Le montage est vide.".into());
    }
    let (mut rate, mut ch) = (44100u32, 1usize);
    for &i in &used {
        if !sources[i].is_file() {
            return Err(format!("Fichier introuvable, déplacé ou supprimé : {}", sources[i].display()));
        }
        let info = probe(&sources[i])?;
        rate = rate.max(info.audio_rate.min(96000));
        ch = ch.max(info.audio_channels.clamp(1, 2) as usize);
    }
    // sources décodées sur le disque : la mémoire ne dépend pas de la durée
    let dir = std::env::temp_dir().join(format!("crisptrim-montage-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let r = render_in(&dir, doc, sources, &used, rate, ch, out, fmt);
    let _ = std::fs::remove_dir_all(&dir);
    if r.is_err() {
        let _ = std::fs::remove_file(out);
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn render_in(dir: &Path, doc: &Doc, sources: &[PathBuf], used: &[usize], rate: u32, ch: usize, out: &Path, fmt: Option<AudioFormat>) -> Result<(), String> {
    let mut files: HashMap<usize, File> = HashMap::new();
    for &i in used {
        let raw = dir.join(format!("{i}.f32"));
        let st = tool("ffmpeg")
            .args(["-nostdin", "-y", "-v", "error", "-i"])
            .arg(&sources[i])
            .args(["-vn", "-ac", &ch.to_string(), "-ar", &rate.to_string(), "-f", "f32le"])
            .arg(&raw)
            .stdin(Stdio::null())
            .status()
            .map_err(|e| format!("ffmpeg : {e}"))?;
        if !st.success() {
            return Err(format!("Lecture impossible : {}", sources[i].display()));
        }
        files.insert(i, File::open(&raw).map_err(|e| e.to_string())?);
    }
    let mut enc = tool("ffmpeg")
        .args(["-y", "-v", "error", "-f", "f32le", "-ar", &rate.to_string(), "-ac", &ch.to_string(), "-i", "-"])
        .args(fmt.map(|f| f.codec()).unwrap_or(&["-c:a", "pcm_s24le"]))
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("ffmpeg : {e}"))?;
    let mut pipe = enc.stdin.take().unwrap();
    let flat = doc.flat(rate);
    let total = flat.iter().map(|f| f.at + f.len).max().unwrap_or(0);
    let block = rate as u64;
    let mut pos = 0;
    while pos < total {
        let n = block.min(total - pos) as usize;
        let mut mix = vec![0f32; n * ch];
        for f in flat.iter().filter(|f| f.at < pos + n as u64 && f.at + f.len > pos) {
            let a = f.at.max(pos);
            let first = f.from + a - f.at;
            let count = ((f.at + f.len).min(pos + n as u64) - a) as usize;
            let data = read_f32(files.get_mut(&f.src).unwrap(), first * ch as u64, count * ch).map_err(|e| e.to_string())?;
            f.mix(pos, n, ch, &mut mix, |i, k| data.get((i - first) as usize * ch + k).copied().unwrap_or(0.0));
        }
        let bytes: Vec<u8> = mix.iter().flat_map(|s| s.clamp(-1.0, 1.0).to_le_bytes()).collect();
        if pipe.write_all(&bytes).is_err() {
            break; // ffmpeg s'est arrêté : son code de sortie le dira
        }
        pos += n as u64;
    }
    drop(pipe);
    match enc.wait() {
        Ok(s) if s.success() => Ok(()),
        _ => Err("ffmpeg n'a pas pu écrire le montage.".into()),
    }
}

fn read_f32(f: &mut File, first: u64, n: usize) -> std::io::Result<Vec<f32>> {
    f.seek(SeekFrom::Start(first * 4))?;
    let mut b = Vec::with_capacity(n * 4);
    f.take(n as u64 * 4).read_to_end(&mut b)?;
    Ok(b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une piste avec trois morceaux de 2 s : [0,2) [2,4) [6,8), tirés de la même source.
    fn doc() -> Doc {
        let mut d = Doc::default();
        for (from, at) in [(0.0, 0.0), (10.0, 2.0), (20.0, 6.0)] {
            d.add(0, Clip::new(0, from, 2.0, at));
        }
        d
    }

    fn spans(d: &Doc, t: usize) -> Vec<(f64, f64, f64)> {
        let r = |x: f64| (x * 1000.0).round() / 1000.0;
        d.tracks[t].clips.iter().map(|c| (r(c.at), r(c.len), r(c.from))).collect()
    }

    #[test]
    fn split_remove_and_close() {
        let mut d = doc();
        assert!(d.split(0, 1.0) && !d.split(0, 1.0) && !d.split(0, 5.0));
        assert_eq!(spans(&d, 0)[..2], [(0.0, 1.0, 0.0), (1.0, 1.0, 1.0)]);
        let mut gap = d.clone();
        d.remove(0..=0, 0.5, 3.0, true);
        assert_eq!(spans(&d, 0), [(0.0, 0.5, 0.0), (0.5, 1.0, 11.0), (3.5, 2.0, 20.0)]);
        gap.remove(0..=0, 0.5, 3.0, false);
        assert_eq!(spans(&gap, 0), [(0.0, 0.5, 0.0), (3.0, 1.0, 11.0), (6.0, 2.0, 20.0)]);
        gap.close_gaps(0);
        assert_eq!(gap.duration(), 3.5);
    }

    #[test]
    fn copy_then_insert_pushes_the_rest() {
        let mut d = doc();
        let c = d.copy(0..=0, 1.0, 3.0);
        assert_eq!(c.tracks[0].len(), 2);
        d.insert(0, 2.0, &c);
        assert_eq!(spans(&d, 0), [(0.0, 2.0, 0.0), (2.0, 1.0, 1.0), (3.0, 1.0, 10.0), (4.0, 2.0, 10.0), (8.0, 2.0, 20.0)]);
        d.insert(1, 0.0, &c);
        assert_eq!(spans(&d, 1), [(0.0, 1.0, 1.0), (1.0, 1.0, 10.0)]);
        let mut ids: Vec<u64> = d.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.id)).collect();
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n);
    }

    #[test]
    fn moving_never_overlaps() {
        let mut d = doc();
        let id = d.tracks[0].clips[0].id;
        d.move_to(id, 0, 4.2);
        assert_eq!(spans(&d, 0), [(2.0, 2.0, 10.0), (4.0, 2.0, 0.0), (6.0, 2.0, 20.0)]);
        d.move_to(id, 0, 20.0);
        assert_eq!(d.duration(), 22.0);
        d.move_to(id, 2, 1.0);
        assert_eq!((d.tracks.len(), spans(&d, 2)), (3, vec![(1.0, 2.0, 0.0)]));
    }

    #[test]
    fn trimming_stops_at_source_and_neighbours() {
        let mut d = doc();
        let (a, b, c) = (d.tracks[0].clips[0].id, d.tracks[0].clips[1].id, d.tracks[0].clips[2].id);
        d.trim(a, false, 9.0, 30.0);
        assert_eq!(d.find(a).unwrap().1.len, 2.0); // le voisin bloque
        d.trim(b, false, 9.0, 13.0);
        assert_eq!(d.find(b).unwrap().1.len, 3.0); // fin de la source
        d.trim(c, true, 5.5, 30.0);
        assert_eq!(spans(&d, 0)[2], (5.5, 2.5, 19.5));
    }

    #[test]
    fn split_is_inaudible_but_edges_fade() {
        let mut d = Doc::default();
        d.add(0, Clip::new(0, 0.0, 1.0, 0.0));
        d.split(0, 0.5);
        let f = d.flat(1000);
        assert_eq!((f[0].fade_out, f[1].fade_in), (0, 0));
        assert!(f[0].fade_in > 0 && f[1].fade_out > 0);
        let mut out = vec![0.0; 1000];
        f.iter().for_each(|f| f.mix(0, 1000, 1, &mut out, |_, _| 0.5));
        assert!(out[10..990].iter().all(|&x| (x - 0.5).abs() < 1e-6) && out[0] == 0.0);
    }

    /// Rendu réel d'un montage enregistré (editor.json), dans tous les formats :
    /// CRISPTRIM_EDIT=editor.json CRISPTRIM_OUT=dossier cargo test --release real_render -- --ignored
    #[test]
    #[ignore]
    fn real_render() {
        #[derive(serde::Deserialize)]
        struct S {
            doc: Doc,
            sources: Vec<PathBuf>,
        }
        let s: S = serde_json::from_str(&std::fs::read_to_string(std::env::var("CRISPTRIM_EDIT").unwrap()).unwrap()).unwrap();
        let dir = PathBuf::from(std::env::var("CRISPTRIM_OUT").unwrap());
        for f in AudioFormat::ALL {
            render(&s.doc, &s.sources, &dir.join(format!("montage.{}", f.ext())), Some(f)).unwrap();
        }
    }
}
