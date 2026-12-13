//! Enregistrement du micro (cpal) dans un WAV 24 bits, avec pause et reprise à un endroit choisi.
//!
//! Le fil audio envoie le son à un fil d'écriture. L'en-tête du fichier est remis à jour chaque seconde :
//! si l'ordinateur s'arrête, l'enregistrement reste lisible.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

const HEADER: u64 = 44;
/// Crêtes du dessin : une toutes les 10 ms.
pub const PEAK_DT: f64 = 0.01;
/// Un WAV classique s'arrête à 4 Go (près de 8 h en mono 48 kHz).
const MAX_BYTES: u64 = 4_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Channels {
    /// Moyenne des deux premières entrées.
    Mono,
    Input1,
    Input2,
    Stereo,
}

impl Channels {
    pub const ALL: [(Channels, &'static str); 4] =
        [(Channels::Mono, "Mono"), (Channels::Input1, "Entrée 1"), (Channels::Input2, "Entrée 2"), (Channels::Stereo, "Stéréo")];

    fn from_u8(v: u8) -> Channels {
        Channels::ALL.get(v as usize).map(|c| c.0).unwrap_or(Channels::Mono)
    }

    fn out(self, inputs: u16) -> u16 {
        if self == Channels::Stereo && inputs >= 2 { 2 } else { 1 }
    }

    /// Son de la carte (entrelacé, `n` entrées) → canaux enregistrés.
    fn map(self, data: &[f32], n: usize) -> Vec<f32> {
        if n < 2 {
            return data.to_vec();
        }
        let frames = data.chunks_exact(n);
        match self {
            Channels::Mono => frames.map(|f| (f[0] + f[1]) * 0.5).collect(),
            Channels::Input1 => frames.map(|f| f[0]).collect(),
            Channels::Input2 => frames.map(|f| f[1]).collect(),
            Channels::Stereo => frames.flat_map(|f| [f[0], f[1]]).collect(),
        }
    }
}

// --------------------------------------------------------------------------- fichier

/// Prise en cours d'écriture.
struct Take {
    file: File,
    rate: u32,
    ch: u16,
    frames: u64,
    peaks: Arc<Mutex<Vec<f32>>>,
    /// Crête de la tranche en cours, et nombre d'échantillons déjà vus.
    bin: (f32, u64),
    /// Position dans le fondu de reprise (`fade()` : terminé).
    faded: u64,
    last_header: u64,
}

impl Take {
    fn new(path: &Path, rate: u32, ch: u16, peaks: Arc<Mutex<Vec<f32>>>) -> io::Result<Take> {
        peaks.lock().unwrap().clear();
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(path)?;
        let mut t = Take { file, rate, ch, frames: 0, peaks, bin: (0.0, 0), faded: 0, last_header: 0 };
        t.faded = t.fade();
        t.header()?;
        Ok(t)
    }

    fn block(&self) -> u64 {
        self.ch as u64 * 3
    }

    /// Durée des fondus de raccord : 5 ms.
    fn fade(&self) -> u64 {
        self.rate as u64 / 200
    }

    fn bin_len(&self) -> u64 {
        (self.rate as u64 / 100).max(1)
    }

    fn header(&mut self) -> io::Result<()> {
        let data = (self.frames * self.block()) as u32;
        let mut h = Vec::with_capacity(HEADER as usize);
        h.extend(b"RIFF");
        h.extend((data + data % 2 + 36).to_le_bytes());
        h.extend(b"WAVEfmt ");
        h.extend(16u32.to_le_bytes());
        h.extend(1u16.to_le_bytes());
        h.extend(self.ch.to_le_bytes());
        h.extend(self.rate.to_le_bytes());
        h.extend((self.rate * self.block() as u32).to_le_bytes());
        h.extend((self.block() as u16).to_le_bytes());
        h.extend(24u16.to_le_bytes());
        h.extend(b"data");
        h.extend(data.to_le_bytes());
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&h)?;
        self.file.seek(SeekFrom::Start(HEADER + self.frames * self.block()))?;
        self.last_header = self.frames;
        Ok(())
    }

    fn push(&mut self, data: &[f32]) -> io::Result<()> {
        if (self.frames + data.len() as u64) * self.block() > MAX_BYTES {
            return Err(io::Error::other("le fichier atteint la taille maximale d'un WAV (4 Go)"));
        }
        let (fade, bin_len) = (self.fade(), self.bin_len());
        let mut bytes = Vec::with_capacity(data.len() * 3);
        let mut done = Vec::new();
        for f in data.chunks_exact(self.ch as usize) {
            let gain = if self.faded < fade { self.faded as f32 / fade as f32 } else { 1.0 };
            self.faded = (self.faded + 1).min(fade);
            for s in f {
                let s = (s * gain).clamp(-1.0, 1.0);
                self.bin.0 = self.bin.0.max(s.abs());
                bytes.extend(&((s * 8_388_607.0) as i32).to_le_bytes()[..3]);
            }
            self.bin.1 += 1;
            if self.bin.1 == bin_len {
                done.push(self.bin.0);
                self.bin = (0.0, 0);
            }
        }
        self.file.write_all(&bytes)?;
        self.frames += data.len() as u64 / self.ch as u64;
        self.peaks.lock().unwrap().extend(done);
        if self.frames - self.last_header >= self.rate as u64 {
            self.header()?;
        }
        Ok(())
    }

    /// Efface tout après `frame` ; la suite s'enregistre à cet endroit, avec un fondu de chaque côté.
    fn cut(&mut self, frame: u64) -> io::Result<()> {
        if frame >= self.frames {
            return Ok(());
        }
        let bins = frame / self.bin_len();
        let frame = bins * self.bin_len();
        let n = self.fade().min(frame);
        let mut tail = vec![0u8; (n * self.block()) as usize];
        let at = HEADER + (frame - n) * self.block();
        self.file.seek(SeekFrom::Start(at))?;
        self.file.read_exact(&mut tail)?;
        for (i, s) in tail.chunks_exact_mut(3).enumerate() {
            let k = (n - 1 - i as u64 / self.ch as u64) as f32 / n as f32;
            let v = i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8;
            s.copy_from_slice(&((v as f32 * k) as i32).to_le_bytes()[..3]);
        }
        self.file.seek(SeekFrom::Start(at))?;
        self.file.write_all(&tail)?;
        self.frames = frame;
        self.file.set_len(HEADER + frame * self.block())?;
        self.peaks.lock().unwrap().truncate(bins as usize);
        self.bin = (0.0, 0);
        self.faded = 0;
        self.header()
    }

    fn finish(mut self) -> io::Result<()> {
        self.header()?;
        if self.frames * self.block() % 2 == 1 {
            self.file.write_all(&[0])?;
        }
        self.file.sync_all()
    }
}

// --------------------------------------------------------------------------- micro

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Recording,
    Paused,
}

enum Msg {
    Data(Vec<f32>),
    Cut(u64),
    /// Met le fichier à jour, puis répond.
    Sync(Sender<()>),
}

#[derive(Default)]
struct Shared {
    recording: AtomicU8,
    channels: AtomicU8,
    /// Crête depuis la dernière lecture (bits d'un f32).
    level: AtomicU32,
    frames: AtomicU64,
    sink: Mutex<Option<Sender<Msg>>>,
    error: Mutex<Option<String>>,
    peaks: Arc<Mutex<Vec<f32>>>,
}

impl Shared {
    fn input(&self, data: &[f32], n: usize) {
        let out = Channels::from_u8(self.channels.load(Ordering::Relaxed)).map(data, n);
        let pk = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        // un f32 positif se compare comme ses bits
        self.level.fetch_max(pk.to_bits(), Ordering::Relaxed);
        if let Ok(sink) = self.sink.lock() {
            if self.recording.load(Ordering::SeqCst) == 1 {
                if let Some(tx) = sink.as_ref() {
                    let _ = tx.send(Msg::Data(out));
                }
            }
        }
    }

    fn fail(&self, e: String) {
        self.error.lock().unwrap().get_or_insert(e);
    }
}

pub struct Recorder {
    sh: Arc<Shared>,
    /// Arrêté quand on le lâche.
    _stream: Option<cpal::Stream>,
    pub rate: u32,
    pub inputs: u16,
    state: State,
    writer: Option<JoinHandle<io::Result<()>>>,
    path: PathBuf,
}

/// Noms des micros disponibles.
pub fn devices() -> Vec<String> {
    let mut v: Vec<String> = cpal::default_host().input_devices().map(|d| d.filter_map(|d| d.name().ok()).collect()).unwrap_or_default();
    v.sort();
    v.dedup();
    v
}

fn build<T>(device: &cpal::Device, cfg: &cpal::StreamConfig, sh: Arc<Shared>) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let n = cfg.channels as usize;
    let sh2 = sh.clone();
    device.build_input_stream(
        cfg,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let f: Vec<f32> = data.iter().map(|s| cpal::Sample::from_sample(*s)).collect();
            sh.input(&f, n);
        },
        move |e| sh2.fail(format!("Le micro s'est arrêté : {e}")),
        None,
    )
}

impl Recorder {
    /// Ouvre le micro (celui du système si `name` est vide ou absent) : le niveau est mesuré, rien n'est enregistré.
    pub fn open(name: Option<&str>, channels: Channels) -> Result<Recorder, String> {
        if let Some(f) = std::env::var_os("CRISPTRIM_FAKE_MIC") {
            return Recorder::fake(Path::new(&f));
        }
        let host = cpal::default_host();
        let named = name.and_then(|n| host.input_devices().ok()?.find(|d| d.name().is_ok_and(|x| x == n)));
        let device = named.or_else(|| host.default_input_device()).ok_or("Aucun micro trouvé.")?;
        let config = device.default_input_config().map_err(|e| format!("Micro inutilisable : {e}"))?;
        let cfg: cpal::StreamConfig = config.clone().into();
        let sh = Arc::new(Shared::default());
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, &cfg, sh.clone()),
            cpal::SampleFormat::I16 => build::<i16>(&device, &cfg, sh.clone()),
            cpal::SampleFormat::I32 => build::<i32>(&device, &cfg, sh.clone()),
            cpal::SampleFormat::U16 => build::<u16>(&device, &cfg, sh.clone()),
            cpal::SampleFormat::I8 => build::<i8>(&device, &cfg, sh.clone()),
            cpal::SampleFormat::U8 => build::<u8>(&device, &cfg, sh.clone()),
            f => return Err(format!("Format du micro non géré ({f}).")),
        }
        .map_err(|e| format!("Impossible d'ouvrir le micro : {e}. Vérifie qu'il est autorisé dans les réglages de confidentialité."))?;
        stream.play().map_err(|e| format!("Impossible de démarrer le micro : {e}"))?;
        let r = Recorder::with(sh, Some(stream), cfg.sample_rate.0, cfg.channels);
        r.set_channels(channels);
        Ok(r)
    }

    /// Essais sans micro : CRISPTRIM_FAKE_MIC=fichier.wav rejoue ce fichier en temps réel.
    fn fake(file: &Path) -> Result<Recorder, String> {
        let audio = super::media::load_audio(file, 48000)?;
        let sh = Arc::new(Shared::default());
        let weak = Arc::downgrade(&sh);
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            for (i, d) in audio.chunks(480).enumerate() {
                let due = std::time::Duration::from_millis(10 * i as u64);
                std::thread::sleep(due.saturating_sub(t0.elapsed()));
                let Some(sh) = weak.upgrade() else { return };
                sh.input(d, 1);
            }
        });
        Ok(Recorder::with(sh, None, 48000, 1))
    }

    fn with(sh: Arc<Shared>, stream: Option<cpal::Stream>, rate: u32, inputs: u16) -> Recorder {
        Recorder { sh, _stream: stream, rate, inputs, state: State::Idle, writer: None, path: PathBuf::new() }
    }

    /// Sans effet pendant une prise : son nombre de canaux est fixé au départ.
    pub fn set_channels(&self, c: Channels) {
        if self.state == State::Idle {
            let i = Channels::ALL.iter().position(|x| x.0 == c).unwrap_or(0);
            self.sh.channels.store(i as u8, Ordering::Relaxed);
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Durée enregistrée, en secondes.
    pub fn time(&self) -> f64 {
        self.sh.frames.load(Ordering::SeqCst) as f64 / self.rate as f64
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Crête (0..1) depuis le dernier appel.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.sh.level.swap(0, Ordering::Relaxed))
    }

    pub fn peaks(&self) -> std::sync::MutexGuard<'_, Vec<f32>> {
        self.sh.peaks.lock().unwrap()
    }

    pub fn take_error(&self) -> Option<String> {
        self.sh.error.lock().unwrap().take()
    }

    pub fn start(&mut self, path: &Path) -> Result<(), String> {
        if self.state != State::Idle {
            return Ok(());
        }
        let ch = Channels::from_u8(self.sh.channels.load(Ordering::Relaxed)).out(self.inputs);
        let mut take = Take::new(path, self.rate, ch, self.sh.peaks.clone()).map_err(|e| format!("Impossible de créer {} : {e}", path.display()))?;
        self.path = path.to_path_buf();
        self.sh.frames.store(0, Ordering::SeqCst);
        let (tx, rx) = channel::<Msg>();
        let sh = self.sh.clone();
        self.writer = Some(std::thread::spawn(move || {
            let mut failed = None;
            for m in rx {
                let r = match m {
                    _ if failed.is_some() => Ok(()),
                    Msg::Data(d) => take.push(&d),
                    Msg::Cut(f) => take.cut(f),
                    Msg::Sync(done) => {
                        let r = take.header();
                        sh.frames.store(take.frames, Ordering::SeqCst);
                        let _ = done.send(());
                        r
                    }
                };
                sh.frames.store(take.frames, Ordering::SeqCst);
                if let Err(e) = r {
                    sh.fail(format!("Écriture impossible : {e}"));
                    failed = Some(e);
                }
            }
            let end = take.finish();
            failed.map_or(end, Err)
        }));
        *self.sh.sink.lock().unwrap() = Some(tx);
        self.sh.recording.store(1, Ordering::SeqCst);
        self.state = State::Recording;
        Ok(())
    }

    fn send(&self, m: Msg) {
        if let Some(tx) = self.sh.sink.lock().unwrap().as_ref() {
            let _ = tx.send(m);
        }
    }

    /// Au retour, le fichier est complet et lisible.
    pub fn pause(&mut self) {
        if self.state != State::Recording {
            return;
        }
        self.sh.recording.store(0, Ordering::SeqCst);
        self.state = State::Paused;
        self.sync();
    }

    fn sync(&self) {
        let (tx, rx) = channel();
        self.send(Msg::Sync(tx));
        let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
    }

    /// Continue à la fin, ou à `at` secondes en effaçant la suite.
    pub fn resume(&mut self, at: Option<f64>) {
        if self.state != State::Paused {
            return;
        }
        if let Some(t) = at {
            self.send(Msg::Cut((t.max(0.0) * self.rate as f64).round() as u64));
            self.sync();
        }
        self.sh.recording.store(1, Ordering::SeqCst);
        self.state = State::Recording;
    }

    /// Termine la prise et ferme le fichier. L'erreur n'empêche pas de garder ce qui a été écrit.
    pub fn finish(&mut self) -> Result<(), String> {
        self.sh.recording.store(0, Ordering::SeqCst);
        self.state = State::Idle;
        *self.sh.sink.lock().unwrap() = None;
        match self.writer.take().map(|w| w.join()) {
            None | Some(Ok(Ok(()))) => Ok(()),
            Some(Ok(Err(e))) => Err(e.to_string()),
            Some(Err(_)) => Err("l'écriture s'est arrêtée".into()),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

// --------------------------------------------------------------------------- noms de fichiers

/// Dossier « Musique » de l'utilisateur, sinon son dossier personnel.
pub fn default_dir() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    ["Music", "Musique"].iter().map(|d| home.join(d)).find(|d| d.is_dir()).unwrap_or(home)
}

/// Chemin libre : « nom.wav », « nom 2.wav »… ; « Enregistrement 1.wav » sans nom.
pub fn free_path(dir: &Path, name: &str) -> PathBuf {
    let clean: String = name.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { ' ' } else { c }).collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    let clean = if clean.to_lowercase().ends_with(".wav") { clean[..clean.len() - 4].trim_end() } else { clean };
    (1..)
        .map(|i| {
            dir.join(match (clean, i) {
                ("", i) => format!("Enregistrement {i}.wav"),
                (n, 1) => format!("{n}.wav"),
                (n, i) => format!("{n} {i}.wav"),
            })
        })
        .find(|p| !p.exists())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crisptrim-rec-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn samples(p: &Path) -> Vec<f32> {
        let b = std::fs::read(p).unwrap();
        let n = u32::from_le_bytes(b[40..44].try_into().unwrap()) as usize;
        b[44..44 + n].chunks_exact(3).map(|s| (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8_388_607.0).collect()
    }

    /// Prise sans carte son : le son est donné à la main, comme le ferait le fil audio.
    #[test]
    fn pause_and_punch_in() {
        let d = tmp("punch");
        let p = free_path(&d, "essai");
        let mut r = Recorder::with(Arc::new(Shared::default()), None, 8000, 1);
        r.start(&p).unwrap();
        r.sh.input(&vec![0.5; 8000], 1);
        r.pause();
        assert_eq!(r.time(), 1.0);
        assert_eq!(samples(&p).len(), 8000); // lisible pendant la pause
        r.sh.input(&vec![0.9; 8000], 1); // rien pendant la pause
        r.resume(Some(0.5));
        r.sh.input(&vec![-0.25; 4000], 1);
        r.finish().unwrap();
        let s = samples(&p);
        assert_eq!(s.len(), 8000);
        assert!((s[2000] - 0.5).abs() < 1e-3 && (s[6000] + 0.25).abs() < 1e-3);
        assert!(s[3999].abs() < 1e-3 && s[4000].abs() < 1e-3, "fondu au raccord");
        assert_eq!(r.peaks().len(), 100);
        assert!((r.peaks()[20] - 0.5).abs() < 1e-3 && (r.peaks()[80] - 0.25).abs() < 1e-3);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Vrai micro : compte les échantillons reçus en 1 s, sans rien écrire sur le disque.
    /// cargo test --release real_mic -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_mic() {
        println!("{:?}", devices());
        let r = Recorder::open(None, Channels::Mono).unwrap();
        let (tx, rx) = channel();
        *r.sh.sink.lock().unwrap() = Some(tx);
        r.sh.recording.store(1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_secs(1));
        r.sh.recording.store(0, Ordering::SeqCst);
        let n: usize = rx.try_iter().map(|m| if let Msg::Data(d) = m { d.len() } else { 0 }).sum();
        println!("{} Hz, {} entrées, {n} échantillons, erreur {:?}", r.rate, r.inputs, r.take_error());
        assert!(n > r.rate as usize / 2);
    }

    #[test]
    fn channels_and_header() {
        assert_eq!(Channels::Mono.map(&[1.0, 0.0, 0.5, 0.5], 2), [0.5, 0.5]);
        assert_eq!(Channels::Input2.map(&[1.0, 0.1, 0.5, 0.2], 2), [0.1, 0.2]);
        assert_eq!(Channels::Stereo.map(&[1.0, 0.1, 9.0], 3), [1.0, 0.1]);
        let d = tmp("stereo");
        let p = d.join("a.wav");
        let mut r = Recorder::with(Arc::new(Shared::default()), None, 48000, 2);
        r.set_channels(Channels::Stereo);
        r.start(&p).unwrap();
        r.sh.input(&[0.1; 4800], 2);
        r.finish().unwrap();
        let b = std::fs::read(&p).unwrap();
        assert_eq!((b[22], b[34], b.len()), (2, 24, 44 + 4800 * 3));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn names_never_overwrite() {
        let d = tmp("noms");
        assert_eq!(free_path(&d, " "), d.join("Enregistrement 1.wav"));
        assert_eq!(free_path(&d, "vpn: partie 1.wav"), d.join("vpn  partie 1.wav"));
        std::fs::write(d.join("vpn.wav"), b"x").unwrap();
        assert_eq!(free_path(&d, "vpn"), d.join("vpn 2.wav"));
        std::fs::remove_dir_all(d).unwrap();
    }
}
