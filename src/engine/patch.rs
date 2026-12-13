//! Refaire un passage : remplace un morceau du son d'un rush par une nouvelle prise, dans un nouveau fichier.
//! L'original n'est jamais modifié.

use super::media::{load_audio, probe, tool, MediaInfo, SAMPLE_RATE};
use super::silence::{auto_threshold, frame_db, FRAME};
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Fondu aux raccords.
const FADE: f64 = 0.005;
/// Silence gardé avant et après la voix de la prise.
const LEAD: f64 = 0.15;
const TAIL: f64 = 0.3;

/// Résultat : `[a, b)` de la source a été remplacé par `len` secondes.
#[derive(Clone, Debug)]
pub struct Patched {
    pub path: PathBuf,
    pub a: f64,
    pub b: f64,
    pub len: f64,
}

/// Endroit le plus calme à ± 0,2 s de `t` : on raccorde entre deux mots, pas au milieu d'un son.
pub fn snap(db: &[f32], t: f64) -> f64 {
    let c = (t / FRAME).round().max(0.0) as i64;
    let lo = (c - 20).max(0) as usize;
    let hi = ((c + 20) as usize).min(db.len().saturating_sub(1));
    (lo..=hi)
        .filter(|&i| i < db.len())
        .map(|i| (db[i].max(-75.0) + (i as i64 - c).abs() as f32 * 0.1, i))
        .min_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(_, i)| i as f64 * FRAME)
        .unwrap_or(t)
}

/// Jusqu'où une prise peut durer sans toucher la parole suivante (vidéo : la durée ne peut pas changer).
pub fn room(db: &[f32], b: f64, duration: f64) -> f64 {
    let thr = auto_threshold(db) as f32;
    let from = ((b / FRAME).round() as usize).min(db.len());
    // un clic isolé ne compte pas : il faut 50 ms de son
    let next = db[from..].windows(5).position(|w| w.iter().all(|&d| d > thr));
    next.map(|i| (from + i) as f64 * FRAME - 0.05).unwrap_or(duration).clamp(b, duration.max(b))
}

/// Niveau de la voix (dB) : 90e centile des tranches au-dessus du silence.
fn voice_level(db: &[f32], thr: f64) -> Option<f32> {
    let mut v: Vec<f32> = db.iter().copied().filter(|&d| d as f64 > thr).collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    (!v.is_empty()).then(|| v[(v.len() - 1) * 9 / 10])
}

/// Partie utile de la prise (début, fin) et gain pour l'accorder au rush.
pub fn prepare(take: &[f32], src_db: &[f32]) -> Result<(f64, f64, f32), String> {
    let db = frame_db(take, SAMPLE_RATE);
    let thr = auto_threshold(&db).max(-60.0); // prise muette : rien ne dépasse
    let loud = |w: &[f32]| w.iter().all(|&d| d as f64 > thr);
    let first = db.windows(5).position(loud).ok_or("On n'entend pas de voix dans cette prise.")?;
    let last = db.windows(5).rposition(loud).unwrap_or(first) + 5;
    let total = take.len() as f64 / SAMPLE_RATE as f64;
    let s = (first as f64 * FRAME - LEAD).max(0.0);
    let e = (last as f64 * FRAME + TAIL).min(total);
    let mut gain = match (voice_level(src_db, auto_threshold(src_db)), voice_level(&db, thr)) {
        (Some(a), Some(b)) => (a - b).clamp(-12.0, 12.0),
        _ => 0.0,
    };
    if gain.abs() < 1.0 {
        gain = 0.0;
    }
    if gain > 0.0 {
        let peak = take.iter().fold(1e-5f32, |m, x| m.max(x.abs()));
        gain = gain.min((-1.0 - 20.0 * peak.log10()).max(0.0));
    }
    Ok((s, e, gain))
}

/// « vpn.mp3 » → « vpn (reprise).wav », puis « vpn (reprise 2).wav ».
fn out_path(info: &MediaInfo) -> PathBuf {
    let stem = info.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let base = match stem.rfind(" (reprise") {
        Some(i) if stem.ends_with(')') => stem[..i].to_string(),
        _ => stem,
    };
    let ext = if info.has_video { info.path.extension().unwrap_or_default().to_string_lossy().to_lowercase() } else { "wav".into() };
    let dir = info.path.parent().unwrap_or(Path::new("."));
    (1..)
        .map(|i| dir.join(if i == 1 { format!("{base} (reprise).{ext}") } else { format!("{base} (reprise {i}).{ext}") }))
        .find(|p| !p.exists())
        .unwrap()
}

fn layout(ch: u32) -> &'static str {
    match ch {
        1 => "mono",
        4 => "quad",
        6 => "5.1",
        8 => "7.1",
        _ => "stereo",
    }
}

/// Remplace `[a, b)` par la prise. Vidéo : l'image est copiée telle quelle, la prise doit donc tenir dans la place.
pub fn replace(info: &MediaInfo, src_db: &[f32], a: f64, b: f64, take: &Path) -> Result<Patched, String> {
    let t = probe(take)?;
    let (s, e, gain) = prepare(&load_audio(take, SAMPLE_RATE)?, src_db)?;
    let mut len = e - s;
    let mut b = b;
    if info.has_video {
        let max = room(src_db, b, info.duration) - a;
        if len > max + 0.02 {
            let fr = |x: f64| format!("{x:.1}").replace('.', ",");
            return Err(format!(
                "Ta prise dure {} s, mais il n'y a que {} s avant la suite de la vidéo. Parle un peu plus vite, ou choisis un passage plus long.",
                fr(len),
                fr(max)
            ));
        }
        b = b.max(a + len).min(info.duration);
        len = b - a; // complété par du silence
    }
    let (rate, lay) = (info.audio_rate.max(8000), layout(info.audio_channels));
    let pan = match (info.audio_channels, t.audio_channels) {
        (1, 2) => "pan=mono|c0=0.5*c0+0.5*c1".to_string(),
        (1, _) => "pan=mono|c0=c0".into(),
        (_, c) => format!("pan={lay}|c0=c0|c1=c{}", if c >= 2 { 1 } else { 0 }),
    };
    let fmt = format!("aformat=sample_fmts=fltp:sample_rates={rate}:channel_layouts={lay}");
    let (mut graph, mut labels, mut n) = (format!("[0:a:0]aresample={rate}:async=1:first_pts=0,{fmt},asplit=2[p][q];"), String::new(), 0);
    if a > 0.02 {
        graph.push_str(&format!("[p]atrim=end={a:.6},afade=t=out:st={:.6}:d={FADE},asetpts=PTS-STARTPTS[x];", a - FADE));
        labels.push_str("[x]");
        n += 1;
    } else {
        graph.push_str("[p]anullsink;");
    }
    graph.push_str(&format!(
        "[1:a:0]{pan},aresample={rate},{fmt},atrim=start={s:.6}:end={e:.6},asetpts=PTS-STARTPTS,volume={gain:.2}dB,afade=t=in:d={FADE},afade=t=out:st={:.6}:d={FADE},apad=whole_dur={len:.6},atrim=end={len:.6}[y];",
        e - s - FADE
    ));
    labels.push_str("[y]");
    n += 1;
    if b < info.duration - 0.02 {
        graph.push_str(&format!("[q]atrim=start={b:.6},asetpts=PTS-STARTPTS,afade=t=in:d={FADE}[z];"));
        labels.push_str("[z]");
        n += 1;
    } else {
        graph.push_str("[q]anullsink;");
    }
    graph.push_str(&format!("{labels}concat=n={n}:v=0:a=1[out]"));

    let path = out_path(info);
    let mut c = tool("ffmpeg");
    c.args(["-nostdin", "-n", "-v", "error", "-i"]).arg(&info.path).arg("-i").arg(take).args(["-filter_complex", &graph]);
    if info.has_video {
        c.args(["-map", "0:v:0", "-map", "[out]"]);
        // autres pistes son (OBS) : gardées telles quelles, leur durée n'a pas changé
        for i in 1..8 {
            c.args(["-map", &format!("0:a:{i}?")]);
        }
        let ext = path.extension().unwrap_or_default().to_string_lossy().into_owned();
        c.args(["-c:v", "copy"]).args(match ext.as_str() {
            "mov" | "mxf" => &["-c:a", "pcm_s24le"][..],
            "avi" => &["-c:a", "pcm_s16le"],
            "mkv" => &["-c:a", "flac"],
            "webm" => &["-c:a", "libopus", "-b:a", "192k"],
            _ => &["-c:a", "aac", "-aac_coder", "fast", "-b:a", "320k", "-movflags", "+faststart"],
        });
    } else {
        c.args(["-map", "[out]", "-c:a", "pcm_s24le"]);
    }
    let r = c.arg(&path).stdin(Stdio::null()).output().map_err(|e| format!("ffmpeg : {e}"))?;
    if !r.status.success() {
        let _ = std::fs::remove_file(&path);
        let msg = String::from_utf8_lossy(&r.stderr).lines().last().unwrap_or_default().to_string();
        return Err(format!("Remplacement impossible : {msg}"));
    }
    Ok(Patched { path, a, b, len })
}

/// Reporte une zone de l'ancien fichier sur le nouveau ; aucune si elle touchait le passage refait.
pub fn shift(p: &Patched, (s, e): (f64, f64)) -> Option<(f64, f64)> {
    if e <= p.a + 0.005 {
        Some((s, e))
    } else if s >= p.b - 0.005 {
        let d = p.len - (p.b - p.a);
        Some((s + d, e + d))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, amp: f32, secs: f32) -> Vec<f32> {
        (0..(secs * 16000.0) as usize).map(|i| amp * (i as f32 * hz * std::f32::consts::TAU / 16000.0).sin()).collect()
    }

    #[test]
    fn snap_finds_the_gap_between_words() {
        let mut db = vec![-20.0f32; 200];
        db[108..114].fill(-70.0);
        let t = snap(&db, 1.0);
        assert!((1.07..=1.14).contains(&t), "{t}");
    }

    #[test]
    fn take_is_trimmed_and_leveled() {
        let src = frame_db(&[vec![0.0; 8000], tone(200.0, 0.4, 1.0), vec![0.0; 8000]].concat(), 16000);
        let take = [vec![0.0; 16000], tone(200.0, 0.1, 1.0), vec![0.0; 16000]].concat();
        let (s, e, g) = prepare(&take, &src).unwrap();
        assert!((s - 0.85).abs() < 0.05 && (e - 2.3).abs() < 0.05, "{s} {e}");
        assert!((g - 12.0).abs() < 0.1, "{g}");
        assert!(prepare(&vec![0.0; 16000], &src).is_err());
    }

    #[test]
    fn zones_follow_the_new_length() {
        let p = Patched { path: PathBuf::new(), a: 2.0, b: 3.0, len: 1.5 };
        assert_eq!(shift(&p, (0.0, 1.0)), Some((0.0, 1.0)));
        assert_eq!(shift(&p, (4.0, 5.0)), Some((4.5, 5.5)));
        assert_eq!(shift(&p, (2.5, 3.5)), None);
    }
}
