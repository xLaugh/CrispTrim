//! Éditeur audio à pistes : couper, déplacer, coller, enregistrer des morceaux, puis exporter le montage.
//!
//! Comme dans Audacity : le bandeau d'un morceau le déplace, ses bords le raccourcissent ou le rallongent,
//! et glisser dans l'onde sélectionne une zone.

use super::panels::{elide, in_rect};
use super::player::{self, MixClip};
use super::recscreen::RecPrefs;
use super::theme::{self, bfont, font, rgba, stroke, Btn, ACCENT, ACCENT2, BORDER, BORDER2, DANGER, FAINT, MUTED, PANEL, PANEL2, PANEL3, TEXT};
use super::timeline::fmt;
use super::{reveal, App, Modal};
use crate::engine::export::AudioFormat;
use crate::engine::media::load_playback_audio;
use crate::engine::project::{self, Clip, Copied, Doc};
use crate::engine::record::{self, Recorder, State, PEAK_DT};
use eframe::egui::{self, Align2, Color32, CornerRadius, CursorIcon, Event, Key, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Largeur des en-têtes de piste, hauteur de la règle, du bandeau des morceaux.
const HEAD: f32 = 78.0;
const RULER: f32 = 24.0;
const BAR: f32 = 18.0;
/// Zone sensible d'un bord de morceau.
const GRIP: f32 = 6.0;
const MAX_TRACKS: usize = 8;
const UNDO_MAX: usize = 200;
/// Crêtes du dessin : une toutes les 5 ms.
const PEAK_HZ: f64 = 200.0;
/// Couleurs des morceaux, une par fichier source.
const COLORS: [(u8, u8, u8); 5] = [(124, 108, 255), (61, 180, 190), (214, 130, 70), (200, 95, 150), (110, 170, 95)];

struct Sound {
    pcm: Arc<Vec<i16>>,
    peaks: Vec<f32>,
    duration: f64,
}

impl Sound {
    fn new(pcm: Arc<Vec<i16>>, rate: u32) -> Sound {
        let ch = player::CHANNELS as usize;
        let hop = ((rate as f64 / PEAK_HZ) as usize).max(1) * ch;
        let peaks = pcm.chunks(hop).map(|c| c.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0).collect();
        Sound { duration: pcm.len() as f64 / ch as f64 / rate as f64, peaks, pcm }
    }
}

struct Source {
    path: PathBuf,
    sound: Option<Sound>,
    loading: Option<Receiver<Result<Vec<i16>, String>>>,
    /// Fichier introuvable ou illisible.
    missing: bool,
}

/// Zone sélectionnée : pistes (de, à) et temps (de, à).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sel {
    tracks: (usize, usize),
    a: f64,
    b: f64,
}

enum Drag {
    None,
    Select { track: usize, t: f64 },
    Seek,
    /// Morceau pris à `grab` secondes de son début.
    Move { id: u64, grab: f64, before: Doc },
    Trim { id: u64, start: bool, before: Doc },
}

/// Ce que devient le rendu en cours.
enum Then {
    /// Rush à analyser (silences, « euh »…).
    Rush,
    File,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    doc: Doc,
    sources: Vec<PathBuf>,
}

pub struct Editor {
    doc: Doc,
    sources: Vec<Source>,
    undo: Vec<Doc>,
    redo: Vec<Doc>,
    sel: Option<Sel>,
    cursor: f64,
    track: usize,
    /// Morceau dont les réglages sont affichés.
    active: Option<u64>,
    copied: Copied,
    /// Vue : premier instant visible, pixels par seconde, largeur.
    start: f64,
    pps: f64,
    width: f32,
    fit: bool,
    drag: Drag,
    /// Dernier mouvement d'un curseur de réglage : une seule annulation par geste.
    slid: Instant,
    /// Le lecteur doit recevoir le montage.
    dirty: bool,
    rec: Option<(Recorder, usize, f64)>,
    render: Option<(Receiver<Result<PathBuf, String>>, Then)>,
    last_file: Option<PathBuf>,
    err: String,
    confirm_new: Option<Instant>,
}

fn save_file() -> PathBuf {
    crate::data_dir().join("editor.json")
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

impl Editor {
    /// Reprend le dernier montage, s'il y en a un.
    pub fn new() -> Editor {
        let saved: Option<Saved> = std::fs::read_to_string(save_file()).ok().and_then(|t| serde_json::from_str(&t).ok());
        let (doc, paths) = saved
            .filter(|s| !s.doc.tracks.is_empty() && s.doc.tracks.iter().all(|t| t.clips.iter().all(|c| c.src < s.sources.len())))
            .map(|s| (s.doc, s.sources))
            .unwrap_or_default();
        Editor {
            sources: paths.into_iter().map(|path| Source { path, sound: None, loading: None, missing: false }).collect(),
            doc,
            undo: Vec::new(),
            redo: Vec::new(),
            sel: None,
            cursor: 0.0,
            track: 0,
            active: None,
            copied: Copied::default(),
            start: 0.0,
            pps: 50.0,
            width: 800.0,
            fit: true,
            drag: Drag::None,
            slid: Instant::now() - Duration::from_secs(9),
            dirty: true,
            rec: None,
            render: None,
            last_file: None,
            err: String::new(),
            confirm_new: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.doc.is_empty()
    }

    pub fn recording(&self) -> bool {
        self.rec.is_some()
    }

    fn save(&self) {
        let s = Saved { doc: self.doc.clone(), sources: self.sources.iter().map(|s| s.path.clone()).collect() };
        if let Ok(t) = serde_json::to_string(&s) {
            let _ = std::fs::create_dir_all(crate::data_dir());
            // écrit à côté puis renommé : un arrêt brutal ne laisse pas un montage à moitié écrit
            let tmp = save_file().with_extension("tmp");
            if std::fs::write(&tmp, t).is_ok() {
                let _ = std::fs::rename(&tmp, save_file());
            }
        }
    }

    /// Note l'état d'avant une modification, pour l'annuler.
    fn commit(&mut self, before: Doc) {
        if before == self.doc {
            return;
        }
        self.undo.push(before);
        if self.undo.len() > UNDO_MAX {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.changed();
    }

    fn changed(&mut self) {
        self.dirty = true;
        self.track = self.track.min(self.doc.tracks.len() - 1);
        if self.active.is_some_and(|id| self.doc.find(id).is_none()) {
            self.active = None;
        }
        self.save();
    }

    fn step_back(&mut self, redo: bool) {
        let (from, to) = if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        if let Some(d) = from.pop() {
            to.push(std::mem::replace(&mut self.doc, d));
            self.sel = None;
            self.changed();
        }
    }

    fn source(&mut self, path: &Path) -> usize {
        if let Some(i) = self.sources.iter().position(|s| s.path == path) {
            return i;
        }
        self.sources.push(Source { path: path.to_path_buf(), sound: None, loading: None, missing: false });
        self.sources.len() - 1
    }

    /// Sélection réelle, dans l'ordre ; aucune si elle est vide.
    fn range(&self) -> Option<Sel> {
        self.sel.filter(|s| s.b - s.a > 0.002)
    }

    fn rows(s: &Sel) -> std::ops::RangeInclusive<usize> {
        s.tracks.0..=s.tracks.1
    }

    fn select_clip(&mut self, id: u64) {
        if let Some((i, c)) = self.doc.find(id) {
            self.sel = Some(Sel { tracks: (i, i), a: c.at, b: c.end() });
            self.cursor = c.at;
            self.track = i;
            self.active = Some(id);
        }
    }

    // ---------------------------------------------------------------- opérations

    fn split(&mut self) {
        let before = self.doc.clone();
        match self.range() {
            Some(s) => Self::rows(&s).for_each(|i| {
                self.doc.split(i, s.a);
                self.doc.split(i, s.b);
            }),
            None => {
                self.doc.split(self.track, self.cursor);
            }
        }
        self.commit(before);
    }

    fn delete(&mut self, close: bool) {
        let Some(s) = self.range() else { return };
        let before = self.doc.clone();
        self.doc.remove(Self::rows(&s), s.a, s.b, close);
        self.sel = None;
        self.cursor = s.a;
        self.commit(before);
    }

    fn copy(&mut self, ctx: &egui::Context) {
        let Some(s) = self.range() else { return };
        let c = self.doc.copy(Self::rows(&s), s.a, s.b);
        if !c.is_empty() {
            // egui ne signale Ctrl + V que si le presse-papiers contient du texte
            // (les essais automatiques laissent le presse-papiers tranquille)
            if std::env::var_os("CRISPTRIM_INPUT").is_none() {
                ctx.copy_text(format!("CrispTrim : extrait de {:.1} s", c.len).replace('.', ","));
            }
            self.copied = c;
        }
    }

    fn paste(&mut self) {
        if self.copied.is_empty() {
            return;
        }
        let before = self.doc.clone();
        // une sélection est remplacée par ce qu'on colle
        if let Some(s) = self.range() {
            self.doc.remove(Self::rows(&s), s.a, s.b, true);
            self.cursor = s.a;
            self.track = s.tracks.0;
        }
        self.doc.insert(self.track, self.cursor, &self.copied);
        let n = self.copied.tracks.len().max(1);
        self.sel = Some(Sel { tracks: (self.track, self.track + n - 1), a: self.cursor, b: self.cursor + self.copied.len });
        self.commit(before);
    }

    fn select_all(&mut self) {
        let d = self.doc.duration();
        self.sel = (d > 0.0).then(|| Sel { tracks: (0, self.doc.tracks.len() - 1), a: 0.0, b: d });
    }

    /// Ajoute des morceaux d'un même fichier à la fin de la piste choisie.
    fn append(&mut self, path: &Path, parts: &[(f64, f64)]) {
        let before = self.doc.clone();
        let src = self.source(path);
        let mut t = self.doc.tracks[self.track].end();
        let first = t;
        for &(a, b) in parts.iter().filter(|p| p.1 - p.0 >= project::MIN_LEN) {
            self.doc.add(self.track, Clip::new(src, a, b - a, t));
            t += b - a;
        }
        self.cursor = first;
        self.sel = None;
        self.fit = true;
        self.commit(before);
    }

    fn zoom(&mut self, f: f64, x: f32) {
        let t = self.start + x as f64 / self.pps;
        self.pps = (self.pps * f).clamp(self.fit_pps().min(20.0), 2000.0);
        self.start = (t - x as f64 / self.pps).max(0.0);
    }

    /// Échelle qui montre tout, avec un peu de place à droite.
    fn fit_pps(&self) -> f64 {
        self.width.max(50.0) as f64 / (self.doc.duration() * 1.05).max(20.0)
    }
}

impl App {
    pub fn open_editor(&mut self) {
        if self.in_take() {
            self.toast("Termine d'abord l'enregistrement en cours.", true);
            return;
        }
        self.close_recorder();
        self.player.pause();
        self.video.stop();
        self.redo_mode = false;
        self.ed_open = true;
        self.ed.dirty = true;
        self.ed.fit = true;
        // premier usage : le rush affiché, déjà coupé
        if self.ed.is_empty() && self.ed.undo.is_empty() {
            self.ed_add_rush(true);
        }
    }

    pub fn close_editor(&mut self) {
        if !self.ed_open {
            return;
        }
        self.ed_stop_rec();
        self.ed_open = false;
        self.player.load(0.0, None);
        self.player_for = None;
    }

    /// Ajoute le rush affiché : seulement ce que CrispTrim garde, ou en entier.
    fn ed_add_rush(&mut self, with_cuts: bool) {
        let Some(v) = &self.view else { return };
        let (Some(info), Some(pcm)) = (v.info.clone(), v.playback.clone()) else { return };
        let keep = self.final_keep();
        let parts = if with_cuts && !keep.is_empty() { keep } else { vec![(0.0, info.duration)] };
        let rate = self.player.rate();
        let i = self.ed.source(&info.path);
        if self.ed.sources[i].sound.is_none() {
            self.ed.sources[i].sound = Some(Sound::new(pcm, rate));
        }
        self.ed.append(&info.path, &parts);
    }

    /// Lecture depuis le curseur, ou de la sélection. À l'arrêt, le curseur reste là où on s'est arrêté.
    fn ed_play(&mut self) {
        if self.ed.recording() {
            self.ed_stop_rec();
            return;
        }
        if self.player.playing() {
            self.player.pause();
            if self.ed.range().is_none() {
                self.ed.cursor = self.player.time();
            }
            return;
        }
        match self.ed.range() {
            Some(s) => self.player.listen(s.a, s.b),
            None => {
                if self.ed.cursor >= self.ed.doc.duration() - 0.01 {
                    self.ed.cursor = 0.0;
                }
                self.player.seek(self.ed.cursor);
                self.player.play();
            }
        }
    }

    /// Enregistre au curseur, sur la piste choisie si la suite est libre, sinon sur une nouvelle piste.
    fn ed_record(&mut self) {
        if self.ed.recording() {
            self.ed_stop_rec();
            return;
        }
        self.player.pause();
        let ed = &mut self.ed;
        ed.err.clear();
        let at = ed.range().map(|s| s.a).unwrap_or(ed.cursor);
        let free = |t: usize| ed.doc.tracks[t].clips.iter().all(|c| c.end() <= at + 0.02);
        let track = std::iter::once(ed.track).chain(0..ed.doc.tracks.len()).find(|&t| free(t)).unwrap_or(ed.doc.tracks.len());
        let dir = self.rec_prefs.dir();
        let open = || -> Result<Recorder, String> {
            let mut r = Recorder::open(self.rec_prefs.device.as_deref(), self.rec_prefs.channels)?;
            r.start(&record::free_path(&dir, ""))?;
            Ok(r)
        };
        match open() {
            Ok(r) => {
                while ed.doc.tracks.len() <= track {
                    ed.doc.tracks.push(Default::default());
                }
                // juste après un morceau : pas de chevauchement de quelques millisecondes
                let at = at.max(ed.doc.tracks[track].end());
                ed.sel = None;
                ed.track = track;
                ed.rec = Some((r, track, at));
            }
            Err(e) => ed.err = e,
        }
    }

    pub fn ed_stop_rec(&mut self) {
        let ed = &mut self.ed;
        let Some((mut r, track, at)) = ed.rec.take() else { return };
        r.pause();
        let len = r.time();
        let res = r.finish();
        let path = r.path().to_path_buf();
        if len < 0.05 {
            let _ = std::fs::remove_file(&path);
            return;
        }
        let before = ed.doc.clone();
        let src = ed.source(&path);
        let id = ed.doc.add(track, Clip::new(src, 0.0, len, at));
        ed.commit(before);
        ed.active = Some(id);
        ed.cursor = at + len;
        if let Err(e) = res {
            ed.err = format!("Enregistrement incomplet : {e}");
        }
    }

    fn ed_render(&mut self, then: Then) {
        let fmt = match then {
            Then::Rush => None,
            Then::File => Some(self.audio_fmt),
        };
        let out = match fmt {
            None => {
                let dir = self.rec_prefs.dir();
                record::free_path(&dir, "Montage")
            }
            Some(f) => {
                let Some(p) = rfd::FileDialog::new()
                    .set_title("Exporter le montage")
                    .set_directory(self.rec_prefs.dir())
                    .set_file_name(format!("Montage.{}", f.ext()))
                    .add_filter(f.ext().to_uppercase(), &[f.ext()])
                    .save_file()
                else {
                    return;
                };
                p.with_extension(f.ext())
            }
        };
        let ed = &mut self.ed;
        if ed.sources.iter().any(|s| s.path == out) {
            ed.err = "Ce fichier fait partie du montage : choisis un autre nom.".into();
            return;
        }
        ed.err.clear();
        let (doc, sources) = (ed.doc.clone(), ed.sources.iter().map(|s| s.path.clone()).collect::<Vec<_>>());
        let (tx, rx) = channel();
        let repaint = self.repaint.clone();
        std::thread::spawn(move || {
            let _ = tx.send(project::render(&doc, &sources, &out, fmt).map(|_| out));
            repaint.request_repaint();
        });
        ed.render = Some((rx, then));
    }

    /// À chaque image : sons à décoder, micro, rendu, raccourcis.
    pub fn ed_tick(&mut self, ctx: &egui::Context) {
        let rate = self.player.rate();
        let used: Vec<usize> = self.ed.doc.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.src)).collect();
        let ed = &mut self.ed;
        for (i, s) in ed.sources.iter_mut().enumerate() {
            if let Some(r) = s.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
                s.loading = None;
                match r {
                    Ok(pcm) => s.sound = Some(Sound::new(Arc::new(pcm), rate)),
                    Err(_) => s.missing = true,
                }
                ed.dirty = true;
            }
            if s.sound.is_none() && s.loading.is_none() && !s.missing && used.contains(&i) {
                if !s.path.is_file() {
                    s.missing = true;
                    continue;
                }
                let (tx, rx) = channel();
                let (path, repaint) = (s.path.clone(), self.repaint.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(load_playback_audio(&path, rate, player::CHANNELS));
                    repaint.request_repaint();
                });
                s.loading = Some(rx);
            }
        }
        if ed.dirty {
            ed.dirty = false;
            let clips = ed
                .doc
                .flat(rate)
                .into_iter()
                .filter_map(|flat| Some(MixClip { pcm: ed.sources[flat.src].sound.as_ref()?.pcm.clone(), flat }))
                .collect();
            self.player.set_mix(clips, ed.doc.duration());
            self.player_for = None;
        }
        if let Some(e) = ed.rec.as_ref().and_then(|r| r.0.take_error()) {
            self.ed_stop_rec();
            self.ed.err = format!("{e} Ce qui est déjà enregistré est gardé.");
        }
        let done = self.ed.render.as_ref().and_then(|(rx, _)| rx.try_recv().ok());
        if let Some(r) = done {
            let then = self.ed.render.take().unwrap().1;
            match (r, then) {
                (Ok(p), Then::Rush) => {
                    self.close_editor();
                    self.add_paths(vec![p.clone()]);
                    self.toast(&format!("Montage ajouté aux rushes : {}", file_name(&p)), false);
                    return;
                }
                (Ok(p), Then::File) => {
                    self.toast(&format!("Exporté : {}", p.display()), false);
                    self.ed.last_file = Some(p);
                }
                (Err(e), _) => self.ed.err = e,
            }
        }
        self.player.tick();
        if self.player.playing() || self.ed.recording() {
            ctx.request_repaint();
        }
        if !ctx.wants_keyboard_input() && self.modal == Modal::None {
            self.ed_keys(ctx);
        }
    }

    fn ed_keys(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        for e in events {
            match e {
                Event::Key { key: Key::Space, pressed: true, repeat: false, .. } => self.ed_play(),
                Event::Key { key: Key::R, pressed: true, repeat: false, modifiers: m, .. } if m.is_none() => self.ed_record(),
                // le montage ne change pas sous un enregistrement
                _ if self.ed.recording() => {}
                Event::Copy => self.ed.copy(ctx),
                Event::Cut => {
                    self.ed.copy(ctx);
                    self.ed.delete(true);
                }
                Event::Paste(_) => self.ed.paste(),
                Event::Key { key, pressed: true, modifiers: m, .. } => match key {
                    Key::Z if m.command && m.shift => self.ed.step_back(true),
                    Key::Z if m.command => self.ed.step_back(false),
                    Key::Y if m.command => self.ed.step_back(true),
                    Key::A if m.command => self.ed.select_all(),
                    Key::L if m.command => self.ed.delete(false),
                    Key::S if m.is_none() => self.ed.split(),
                    Key::Delete | Key::Backspace => self.ed.delete(true),
                    Key::Escape => self.ed.sel = None,
                    Key::Home | Key::End => {
                        self.ed.cursor = if key == Key::Home { 0.0 } else { self.ed.doc.duration() };
                        self.ed.sel = None;
                        self.player.seek(self.ed.cursor);
                        self.ed.start = if key == Key::Home { 0.0 } else { (self.ed.cursor - self.ed.width as f64 / self.ed.pps * 0.9).max(0.0) };
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

// =========================================================================== centre

pub fn show(app: &mut App, ui: &mut Ui, full: Rect) {
    let r = full.shrink(14.0);
    let narrow = r.width() < 640.0;
    let bar = Rect::from_min_size(r.min, Vec2::new(r.width(), if narrow { 78.0 } else { 38.0 }));
    toolbar(app, ui, bar, narrow);
    let hint = Rect::from_min_size(Pos2::new(r.left(), r.bottom() - 18.0), Vec2::new(r.width(), 18.0));
    let area = Rect::from_min_max(Pos2::new(r.left(), bar.bottom() + 12.0), Pos2::new(r.right(), hint.top() - 10.0));
    tracks(app, ui, area);
    let p = ui.painter();
    let (msg, color) = if !app.ed.err.is_empty() {
        (app.ed.err.clone(), DANGER)
    } else if app.ed.recording() {
        ("Enregistrement… R ou Espace pour arrêter.".into(), DANGER)
    } else {
        ("Glisse dans l'onde pour sélectionner, par le bandeau pour déplacer, par un bord pour raccourcir.".into(), FAINT)
    };
    p.text(hint.left_center(), Align2::LEFT_CENTER, elide(ui, &msg, font(12.0), r.width()), font(12.0), color);
}

/// Bouton de la barre : icône, et libellé s'il y a la place.
fn tool(ui: &mut Ui, icon: &str, label: &str, tip: &str, on: bool) -> bool {
    let text = if label.is_empty() { icon.to_string() } else { format!("{icon}  {label}") };
    let w = if label.is_empty() { 34.0 } else { theme::text_width(ui, &text, font(13.0)) + 22.0 };
    theme::button(ui, Vec2::new(w, 34.0), Btn::Normal, &text, "", on, font(13.0)).on_hover_text(tip).clicked()
}

fn toolbar(app: &mut App, ui: &mut Ui, r: Rect, narrow: bool) {
    let playing = app.player.playing();
    let rec = app.ed.recording();
    let empty = app.ed.is_empty();
    let has = app.ed.range().is_some() && !rec;
    let wide = r.width() > 780.0;
    let row = |k: f32| Rect::from_min_size(Pos2::new(r.left(), r.top() + 40.0 * k), Vec2::new(r.width(), 38.0));
    in_rect(ui, row(0.0), |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let icon = if playing || rec { "■" } else { "▶" };
            if theme::icon_button(ui, Vec2::new(44.0, 38.0), icon, 14.0, true).on_hover_text("Lire / arrêter (Espace)").clicked() && (!empty || rec) {
                app.ed_play();
            }
            let (br, resp) = ui.allocate_exact_size(Vec2::new(44.0, 38.0), Sense::click());
            let p = ui.painter();
            p.rect(br, CornerRadius::same(9), if rec { rgba(255, 93, 108, 0.22) } else if resp.hovered() { PANEL3 } else { PANEL2 }, stroke(1.0, if rec { DANGER } else { BORDER }), StrokeKind::Inside);
            p.circle_filled(br.center(), 7.5, DANGER);
            if resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Enregistrer au curseur (R)").clicked() {
                app.ed_record();
            }
            let t = match &app.ed.rec {
                Some((r, _, at)) => at + r.time(),
                None if playing => app.player.time(),
                None => app.ed.range().map(|s| s.a).unwrap_or(app.ed.cursor),
            };
            let (tr, _) = ui.allocate_exact_size(Vec2::new(84.0, 38.0), Sense::hover());
            ui.painter().text(tr.center(), Align2::CENTER_CENTER, fmt(t, true).replace('.', ","), bfont(17.0), if rec { DANGER } else { TEXT });
            if !narrow {
                edit_tools(app, ui, has, rec, wide);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if theme::button(ui, Vec2::new(74.0, 34.0), Btn::Ghost, "Fermer", "", !rec, font(13.0)).on_hover_text("Le montage est gardé").clicked() {
                    app.close_editor();
                }
                let mid = app.ed.width / 2.0;
                if tool(ui, "+", "", "Zoomer (Ctrl + molette)", true) {
                    app.ed.zoom(1.6, mid);
                }
                if tool(ui, "⤢", "", "Tout voir", true) {
                    app.ed.fit = true;
                }
                if tool(ui, "−", "", "Dézoomer", true) {
                    app.ed.zoom(1.0 / 1.6, mid);
                }
            });
        });
    });
    if narrow {
        in_rect(ui, row(1.0), |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                edit_tools(app, ui, has, rec, false);
            });
        });
    }
}

fn edit_tools(app: &mut App, ui: &mut Ui, has: bool, rec: bool, wide: bool) {
    let l = |s: &'static str| if wide { s } else { "" };
    let can_split = !rec && (has || app.ed.doc.clip_at(app.ed.track, app.ed.cursor).is_some());
    if tool(ui, "✂", l("Séparer"), "Séparer en deux au curseur, ou aux bords de la sélection (S)", can_split) {
        app.ed.split();
    }
    if tool(ui, "✕", l("Supprimer"), "Supprimer la sélection et rapprocher la suite (Suppr). Ctrl + L : laisser un silence à la place.", has) {
        app.ed.delete(true);
    }
    if tool(ui, "⧉", "", "Copier la sélection (Ctrl + C)", has) {
        app.ed.copy(ui.ctx());
    }
    if tool(ui, "⎘", "", "Coller au curseur ; la suite est repoussée (Ctrl + V)", !rec && !app.ed.copied.is_empty()) {
        app.ed.paste();
    }
    if tool(ui, "↶", "", "Annuler (Ctrl + Z)", !rec && !app.ed.undo.is_empty()) {
        app.ed.step_back(false);
    }
    if tool(ui, "↷", "", "Rétablir (Ctrl + Y)", !rec && !app.ed.redo.is_empty()) {
        app.ed.step_back(true);
    }
}

/// Ce qui se trouve sous la souris.
#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Ruler,
    Body(usize),
    Bar(u64),
    Edge(u64, bool),
    Below,
}

struct Geo {
    area: Rect,
    lanes: Rect,
    lane_h: f32,
    n: usize,
    start: f64,
    pps: f64,
}

impl Geo {
    fn x(&self, t: f64) -> f32 {
        self.lanes.left() + ((t - self.start) * self.pps) as f32
    }

    fn t(&self, x: f32) -> f64 {
        (self.start + (x - self.lanes.left()) as f64 / self.pps).max(0.0)
    }

    fn lane(&self, i: usize) -> Rect {
        Rect::from_min_size(Pos2::new(self.lanes.left(), self.lanes.top() + i as f32 * self.lane_h), Vec2::new(self.lanes.width(), self.lane_h - 4.0))
    }

    fn track(&self, y: f32) -> usize {
        ((y - self.lanes.top()) / self.lane_h).floor().max(0.0) as usize
    }

    fn clip(&self, i: usize, c: &Clip) -> Rect {
        let l = self.lane(i);
        Rect::from_min_max(Pos2::new(self.x(c.at), l.top()), Pos2::new(self.x(c.end()).max(self.x(c.at) + 2.0), l.bottom()))
    }

    fn hit(&self, doc: &Doc, p: Pos2) -> Hit {
        if p.y < self.lanes.top() {
            return Hit::Ruler;
        }
        let i = self.track(p.y);
        if i >= self.n {
            return Hit::Below;
        }
        for c in &doc.tracks[i].clips {
            let r = self.clip(i, c);
            if p.x < r.left() || p.x >= r.right() || p.y > r.bottom() {
                continue;
            }
            // les bords ne mangent pas tout un petit morceau
            let g = GRIP.min(r.width() / 4.0);
            if p.x < r.left() + g {
                return Hit::Edge(c.id, true);
            }
            if p.x >= r.right() - g {
                return Hit::Edge(c.id, false);
            }
            if p.y < r.top() + BAR {
                return Hit::Bar(c.id);
            }
        }
        Hit::Body(i)
    }
}

fn tracks(app: &mut App, ui: &mut Ui, area: Rect) {
    let playing = app.player.playing();
    let play_t = app.player.time();
    let rec = app.ed.recording();
    let ed = &mut app.ed;
    let lanes = Rect::from_min_max(Pos2::new(area.left() + HEAD, area.top() + RULER), area.max);
    ed.width = lanes.width();
    if std::mem::take(&mut ed.fit) {
        ed.start = 0.0;
        ed.pps = ed.fit_pps();
    }
    // la vue suit la lecture et l'enregistrement
    let vis = ed.width as f64 / ed.pps;
    let head = match &ed.rec {
        Some((r, _, at)) => Some(at + r.time()),
        None => playing.then_some(play_t),
    };
    if let Some(t) = head {
        if matches!(ed.drag, Drag::None) && (t > ed.start + vis * 0.95 || t < ed.start) {
            ed.start = (t - vis * 0.1).max(0.0);
        }
    }
    let n = ed.doc.tracks.len();
    // place d'une rangée de plus en bas : « + Piste », et pour y déposer un morceau
    let lane_h = ((lanes.height() - 40.0) / n as f32).clamp(40.0, 150.0);
    let geo = Geo { area, lanes, lane_h, n, start: ed.start, pps: ed.pps };

    let sense = Rect::from_min_max(Pos2::new(lanes.left(), area.top()), area.max);
    let resp = ui.interact(sense, egui::Id::new("editor-lanes"), Sense::click_and_drag());
    if !rec {
        pointer(ed, ui, &resp, &geo, &mut app.player);
    }
    if resp.hovered() {
        let (zoom, scroll, hover) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta, i.pointer.hover_pos()));
        if zoom != 1.0 {
            ed.zoom((zoom as f64).powf(0.6).clamp(0.9, 1.1), hover.map(|h| h.x - lanes.left()).unwrap_or(0.0));
        } else if scroll != Vec2::ZERO {
            let end = (ed.doc.duration() - vis * 0.2).max(0.0);
            ed.start = (ed.start - (scroll.x + scroll.y) as f64 / ed.pps).clamp(0.0, end.max(ed.start.min(end)));
        }
    }
    draw(ed, ui, &geo, head);
    heads(ed, ui, &geo, rec);
}

fn pointer(ed: &mut Editor, ui: &Ui, resp: &egui::Response, geo: &Geo, player: &mut player::Player) {
    let (origin, shift) = ui.input(|i| (i.pointer.press_origin(), i.modifiers.shift));
    let Some(pos) = resp.interact_pointer_pos() else {
        if let Some(h) = resp.hover_pos() {
            let icon = match geo.hit(&ed.doc, h) {
                Hit::Edge(..) => CursorIcon::ResizeHorizontal,
                Hit::Bar(_) => CursorIcon::Grab,
                Hit::Body(_) => CursorIcon::Text,
                Hit::Ruler => CursorIcon::PointingHand,
                Hit::Below => CursorIcon::Default,
            };
            ui.ctx().set_cursor_icon(icon);
        }
        return;
    };
    let t = geo.t(pos.x);
    if resp.drag_started() {
        let o = origin.unwrap_or(pos);
        let before = ed.doc.clone();
        ed.drag = match geo.hit(&ed.doc, o) {
            Hit::Ruler => Drag::Seek,
            Hit::Body(i) => Drag::Select { track: i, t: ed.snap(geo.t(o.x), None) },
            Hit::Bar(id) => {
                ed.active = Some(id);
                let at = ed.doc.find(id).map(|c| c.1.at).unwrap_or(0.0);
                Drag::Move { id, grab: geo.t(o.x) - at, before }
            }
            Hit::Edge(id, start) => {
                ed.active = Some(id);
                Drag::Trim { id, start, before }
            }
            Hit::Below => Drag::None,
        };
    }
    if resp.clicked() {
        match geo.hit(&ed.doc, pos) {
            Hit::Bar(id) | Hit::Edge(id, _) => ed.select_clip(id),
            Hit::Body(i) if shift => {
                // étend la sélection jusqu'ici
                let (tr, from) = ed.range().map(|s| (s.tracks, if t < s.a { s.b } else { s.a })).unwrap_or(((ed.track, ed.track), ed.cursor));
                ed.sel = Some(Sel { tracks: (tr.0.min(i), tr.1.max(i)), a: from.min(t), b: from.max(t) });
            }
            Hit::Body(i) => {
                ed.sel = None;
                ed.track = i;
                ed.cursor = ed.snap(t, None);
                ed.active = ed.doc.clip_at(i, t).map(|c| c.id);
                player.seek(ed.cursor);
            }
            Hit::Ruler => {
                ed.sel = None;
                ed.cursor = t;
                player.seek(t);
            }
            Hit::Below => ed.sel = None,
        }
    }
    if resp.double_clicked() {
        if let Some(c) = ed.doc.clip_at(geo.track(pos.y), t).map(|c| c.id) {
            ed.select_clip(c);
        }
    }
    let stop = resp.drag_stopped();
    if resp.dragged() || stop {
        // au bord de l'écran, la vue défile
        let push = (pos.x - geo.lanes.right()).max(0.0) - (geo.lanes.left() - pos.x).max(0.0);
        if push != 0.0 && resp.dragged() {
            ed.start = (ed.start + push.clamp(-40.0, 40.0) as f64 * 0.3 / ed.pps).max(0.0);
            ui.ctx().request_repaint();
        }
        match std::mem::replace(&mut ed.drag, Drag::None) {
            Drag::Seek => {
                ed.sel = None;
                ed.cursor = t;
                player.seek(t);
                ed.drag = Drag::Seek;
            }
            Drag::Select { track, t: from } => {
                let to = ed.snap(t, None);
                let i = geo.track(pos.y.max(geo.lanes.top())).min(geo.n - 1);
                ed.sel = Some(Sel { tracks: (track.min(i), track.max(i)), a: from.min(to), b: from.max(to) });
                ed.cursor = from.min(to);
                ed.track = track.min(i);
                ed.drag = Drag::Select { track, t: from };
            }
            Drag::Move { id, grab, before } => {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                ed.doc = before.clone();
                let len = ed.doc.find(id).map(|c| c.1.len).unwrap_or(0.0);
                let want = (t - grab).max(0.0);
                // le début ou la fin s'aimante aux autres morceaux et au curseur
                let (a, b) = (ed.snap(want, Some(id)), ed.snap(want + len, Some(id)) - len);
                let want = if (a - want).abs() > 1e-9 { a } else { b.max(0.0) };
                let i = geo.track(pos.y.max(geo.lanes.top())).min(geo.n).min(MAX_TRACKS - 1);
                ed.doc.move_to(id, i, want);
                ed.select_clip(id);
                ed.dirty = true;
                ed.drag = Drag::Move { id, grab, before };
            }
            Drag::Trim { id, start, before } => {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                ed.doc = before.clone();
                let src = ed.doc.find(id).map(|c| c.1.src);
                let len = src.and_then(|s| ed.sources[s].sound.as_ref()).map(|s| s.duration);
                // source pas encore chargée : on ne peut que raccourcir
                let len = len.unwrap_or_else(|| ed.doc.find(id).map(|c| c.1.from + c.1.len).unwrap_or(0.0));
                let to = ed.snap(t, Some(id));
                ed.doc.trim(id, start, to, len);
                ed.select_clip(id);
                ed.dirty = true;
                ed.drag = Drag::Trim { id, start, before };
            }
            Drag::None => {}
        }
    }
    if stop {
        match std::mem::replace(&mut ed.drag, Drag::None) {
            Drag::Move { before, .. } | Drag::Trim { before, .. } => ed.commit(before),
            _ => {}
        }
        if ed.range().is_none() {
            ed.sel = None;
        }
    }
}

impl Editor {
    /// Aimante `t` au bord d'un morceau, au curseur ou au début, à moins de 7 pixels.
    fn snap(&self, t: f64, skip: Option<u64>) -> f64 {
        let edges = self.doc.tracks.iter().flat_map(|t| &t.clips).filter(|c| Some(c.id) != skip).flat_map(|c| [c.at, c.end()]);
        // pendant un déplacement, le curseur suit le morceau : il ne compte pas
        let cursor = skip.is_none().then_some(self.cursor);
        edges
            .chain(cursor)
            .chain([0.0])
            .filter(|e| (e - t).abs() * self.pps < 7.0)
            .min_by(|a, b| (a - t).abs().partial_cmp(&(b - t).abs()).unwrap_or(std::cmp::Ordering::Equal))
            .unwrap_or(t)
    }
}

fn draw(ed: &Editor, ui: &Ui, geo: &Geo, head: Option<f64>) {
    let p = ui.painter().with_clip_rect(geo.area);
    let full = Rect::from_min_max(Pos2::new(geo.lanes.left(), geo.area.top()), geo.area.max);
    p.rect_filled(full, CornerRadius::same(8), theme::BG);
    // règle
    let p = ui.painter().with_clip_rect(full);
    p.rect_filled(Rect::from_min_size(full.min, Vec2::new(full.width(), RULER)), CornerRadius::ZERO, Color32::from_rgb(0x0e, 0x11, 0x17));
    let steps = [0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0];
    let step = steps.into_iter().find(|s| s * geo.pps >= 70.0).unwrap_or(3600.0);
    let mut k = (geo.start / step).floor();
    while geo.x(k * step) < full.right() {
        let x = geo.x(k * step).round() + 0.5;
        p.line_segment([Pos2::new(x, full.top() + RULER - 6.0), Pos2::new(x, full.top() + RULER)], stroke(1.0, BORDER2));
        p.text(Pos2::new(x + 4.0, full.top() + 10.0), Align2::LEFT_CENTER, fmt(k * step, step < 1.0), font(11.0), FAINT);
        k += 1.0;
    }
    for (i, t) in ed.doc.tracks.iter().enumerate() {
        let lane = geo.lane(i);
        p.rect_filled(lane, CornerRadius::ZERO, if i == ed.track { PANEL2 } else { PANEL });
        for c in &t.clips {
            let r = geo.clip(i, c);
            if r.right() >= full.left() && r.left() <= full.right() {
                draw_clip(ed, ui, &p, geo, r, c, t.mute);
            }
        }
        if let Some((rec, _, at)) = ed.rec.as_ref().filter(|r| r.1 == i) {
            draw_rec(&p, geo, lane, rec, *at);
        }
    }
    if let Some(s) = ed.range() {
        let r = Rect::from_min_max(Pos2::new(geo.x(s.a), geo.lane(s.tracks.0).top()), Pos2::new(geo.x(s.b), geo.lane(s.tracks.1).bottom()));
        p.rect(r, CornerRadius::ZERO, rgba(255, 255, 255, 0.13), stroke(1.0, rgba(255, 255, 255, 0.6)), StrokeKind::Inside);
        p.rect_filled(Rect::from_min_max(Pos2::new(r.left(), full.top() + RULER - 4.0), Pos2::new(r.right(), full.top() + RULER)), CornerRadius::ZERO, ACCENT);
    }
    let vline = |t: f64, top: f32, bottom: f32, s: Stroke| {
        let x = geo.x(t).round() + 0.5;
        if x >= full.left() - 1.0 {
            p.line_segment([Pos2::new(x, top), Pos2::new(x, bottom)], s);
        }
    };
    if ed.range().is_none() && !ed.recording() {
        let l = geo.lane(ed.track);
        vline(ed.cursor, full.top() + RULER - 8.0, l.bottom(), stroke(1.5, ACCENT2));
    }
    if let Some(t) = head {
        vline(t, full.top(), geo.lane(geo.n - 1).bottom(), stroke(1.5, if ed.recording() { DANGER } else { Color32::WHITE }));
    }
    if ed.is_empty() && !ed.recording() {
        let l = geo.lane(0);
        p.text(l.center() - Vec2::new(0.0, 10.0), Align2::CENTER_CENTER, "Montage vide", bfont(15.0), TEXT);
        p.text(l.center() + Vec2::new(0.0, 14.0), Align2::CENTER_CENTER, "Ajoute un rush depuis la droite, ou enregistre avec R.", font(13.0), MUTED);
    }
}

fn draw_clip(ed: &Editor, ui: &Ui, p: &egui::Painter, geo: &Geo, r: Rect, c: &Clip, mute: bool) {
    let (cr, cg, cb) = COLORS[c.src % COLORS.len()];
    let dim = if mute { 0.35 } else { 1.0 };
    let active = ed.active == Some(c.id);
    let src = &ed.sources[c.src];
    p.rect(r, CornerRadius::same(5), rgba(cr, cg, cb, 0.16 * dim), stroke(1.0, rgba(cr, cg, cb, if active { 1.0 } else { 0.55 * dim })), StrokeKind::Inside);
    let bar = Rect::from_min_size(r.min, Vec2::new(r.width(), BAR));
    p.rect_filled(bar, CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 }, rgba(cr, cg, cb, if active { 0.75 } else { 0.4 } * dim));
    // nom, toujours visible quand le morceau dépasse à gauche
    let x0 = r.left().max(geo.lanes.left()) + 7.0;
    if r.right() - x0 > 34.0 {
        let name = src.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let name = elide(ui, &name, font(11.0), r.right() - x0 - 7.0);
        p.text(Pos2::new(x0, bar.center().y), Align2::LEFT_CENTER, name, font(11.0), Color32::WHITE.gamma_multiply(0.9 * dim));
    }
    let wave = Rect::from_min_max(Pos2::new(r.left(), bar.bottom() + 2.0), Pos2::new(r.right(), r.bottom() - 2.0));
    let mid = wave.center().y;
    let Some(s) = &src.sound else {
        let msg = if src.missing { "Fichier introuvable" } else { "Chargement…" };
        if r.width() > 110.0 {
            p.text(wave.center(), Align2::CENTER_CENTER, msg, font(12.0), if src.missing { DANGER } else { MUTED });
        }
        return;
    };
    let half = (wave.height() / 2.0).max(2.0);
    let gain = 10f32.powf(c.gain as f32 / 20.0);
    let (xa, xb) = (r.left().max(geo.lanes.left()) as i32, r.right().min(geo.lanes.right()) as i32);
    let col = rgba(cr.saturating_add(70), cg.saturating_add(70), cb.saturating_add(50), 0.95 * dim);
    for x in xa..xb {
        let at = |x: f32| geo.start + (x - geo.lanes.left()) as f64 / geo.pps - c.at;
        let (t0, t1) = (at(x as f32).max(0.0), at(x as f32 + 1.0));
        let i0 = ((c.from + t0) * PEAK_HZ) as usize;
        let i1 = (((c.from + t1) * PEAK_HZ) as usize).max(i0 + 1).min(s.peaks.len());
        if i0 >= i1 {
            continue;
        }
        let mut v = s.peaks[i0..i1].iter().fold(0f32, |m, x| m.max(*x)) * gain;
        if t0 < c.fade_in {
            v *= (t0 / c.fade_in) as f32;
        }
        if c.len - t0 < c.fade_out {
            v *= ((c.len - t0) / c.fade_out) as f32;
        }
        let h = (v.min(1.0).sqrt() * half).max(0.5);
        p.line_segment([Pos2::new(x as f32 + 0.5, mid - h), Pos2::new(x as f32 + 0.5, mid + h)], stroke(1.0, if v > 1.0 { DANGER } else { col }));
    }
    // pentes des fondus
    let line = stroke(1.0, Color32::WHITE.gamma_multiply(0.6 * dim));
    if c.fade_in > 0.0 {
        p.line_segment([wave.left_bottom(), Pos2::new(geo.x(c.at + c.fade_in), wave.top())], line);
    }
    if c.fade_out > 0.0 {
        p.line_segment([Pos2::new(geo.x(c.end() - c.fade_out), wave.top()), wave.right_bottom()], line);
    }
}

fn draw_rec(p: &egui::Painter, geo: &Geo, lane: Rect, rec: &Recorder, at: f64) {
    let r = Rect::from_min_max(Pos2::new(geo.x(at), lane.top()), Pos2::new(geo.x(at + rec.time()).max(geo.x(at) + 2.0), lane.bottom()));
    p.rect(r, CornerRadius::same(5), rgba(255, 93, 108, 0.14), stroke(1.0, DANGER), StrokeKind::Inside);
    let peaks = rec.peaks();
    let (mid, half) = (r.center().y, r.height() / 2.0 - 3.0);
    for x in r.left().max(geo.lanes.left()) as i32..r.right().min(geo.lanes.right()) as i32 {
        let t = geo.start + (x as f32 - geo.lanes.left()) as f64 / geo.pps - at;
        let i0 = (t.max(0.0) / PEAK_DT) as usize;
        let i1 = (((t + 1.0 / geo.pps) / PEAK_DT) as usize).max(i0 + 1).min(peaks.len());
        if i0 < i1 {
            let v = peaks[i0..i1].iter().fold(0f32, |m, x| m.max(*x));
            let h = (v.sqrt() * half).max(0.5);
            p.line_segment([Pos2::new(x as f32 + 0.5, mid - h), Pos2::new(x as f32 + 0.5, mid + h)], stroke(1.0, DANGER));
        }
    }
}

/// En-têtes : nom, muet, suppression ; et « + Piste » dessous.
fn heads(ed: &mut Editor, ui: &mut Ui, geo: &Geo, rec: bool) {
    let mut remove = None;
    let mut mute = None;
    for i in 0..geo.n {
        let l = geo.lane(i);
        let r = Rect::from_min_max(Pos2::new(geo.area.left(), l.top()), Pos2::new(geo.lanes.left() - 4.0, l.bottom()));
        let resp = ui.interact(r, egui::Id::new(("ed-head", i)), Sense::click());
        let on = i == ed.track;
        ui.painter().rect(r, CornerRadius::same(7), if on { PANEL3 } else { PANEL2 }, stroke(1.0, if on { BORDER2 } else { BORDER }), StrokeKind::Inside);
        ui.painter().text(Pos2::new(r.left() + 9.0, r.top() + 13.0), Align2::LEFT_CENTER, format!("Piste {}", i + 1), font(12.0), if on { TEXT } else { MUTED });
        if resp.clicked() {
            ed.track = i;
        }
        let is_mute = ed.doc.tracks[i].mute;
        // piste basse : les boutons passent à droite du nom
        let y = if r.height() > 52.0 { r.top() + 26.0 } else { r.bottom() - 21.0 };
        let small = |k: f32, label: &str, tip: &str, lit: bool| {
            let b = Rect::from_min_size(Pos2::new(r.left() + 8.0 + k * 26.0, y), Vec2::new(22.0, 19.0));
            let resp = ui.interact(b, egui::Id::new(("ed-head-b", i, k as i32)), Sense::click());
            let p = ui.painter();
            p.rect(b, CornerRadius::same(5), if lit { ACCENT } else if resp.hovered() { BORDER2 } else { PANEL }, stroke(1.0, BORDER2), StrokeKind::Inside);
            p.text(b.center(), Align2::CENTER_CENTER, label, font(11.0), if lit { Color32::WHITE } else { MUTED });
            resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip).clicked()
        };
        if small(0.0, "M", "Couper le son de la piste", is_mute) && !rec {
            mute = Some(i);
        }
        if geo.n > 1 && small(1.0, "✕", "Supprimer la piste (Ctrl + Z pour annuler)", false) && !rec {
            remove = Some(i);
        }
    }
    if geo.n < MAX_TRACKS {
        let y = geo.lanes.top() + geo.n as f32 * geo.lane_h + 2.0;
        let r = Rect::from_min_size(Pos2::new(geo.area.left(), y), Vec2::new(HEAD - 4.0, 28.0));
        in_rect(ui, r, |ui| {
            if theme::button(ui, r.size(), Btn::Ghost, "+ Piste", "", !rec, font(12.0)).clicked() {
                let before = ed.doc.clone();
                ed.doc.tracks.push(Default::default());
                ed.track = geo.n;
                ed.commit(before);
            }
        });
    }
    if mute.is_some() || remove.is_some() {
        let before = ed.doc.clone();
        if let Some(i) = mute {
            ed.doc.tracks[i].mute ^= true;
        }
        if let Some(i) = remove {
            ed.doc.tracks.remove(i);
            ed.sel = None;
        }
        ed.commit(before);
    }
}

// =========================================================================== panneau de droite

fn title(ui: &mut Ui, s: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(s).font(bfont(13.5)).color(TEXT));
}

/// Libellé, valeur et curseur.
fn setting(ui: &mut Ui, label: &str, value: &mut f64, range: (f64, f64, f64), on: bool, show: impl Fn(f64) -> String) -> bool {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 18.0), Sense::hover());
    let c = if on { MUTED } else { FAINT };
    ui.painter().text(r.left_center(), Align2::LEFT_CENTER, label, font(12.5), c);
    ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, if on { show(*value) } else { "–".into() }, font(12.5), if on { TEXT } else { FAINT });
    theme::slider(ui, value, range.0, range.1, range.2, on)
}

pub fn side(app: &mut App, ui: &mut Ui) {
    let full = ui.max_rect().shrink2(Vec2::new(16.0, 12.0));
    in_rect(ui, full, |ui| {
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width(full.width() - 6.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            let w = full.width() - 6.0;
            clip_settings(app, ui);
            ui.separator();
            rush_box(app, ui, w);
            ui.separator();
            mic(app, ui, w);
            ui.separator();
            export_box(app, ui, w);
            ui.separator();
            title(ui, "Raccourcis");
            for (k, what) in [
                ("Espace", "lire, arrêter"),
                ("R", "enregistrer au curseur"),
                ("S", "séparer"),
                ("Suppr", "supprimer et rapprocher"),
                ("Ctrl + L", "remplacer par du silence"),
                ("Ctrl + X, C, V", "couper, copier, coller"),
                ("Ctrl + Z, Y", "annuler, rétablir"),
                ("Maj + clic", "étendre la sélection"),
            ] {
                let (r, _) = ui.allocate_exact_size(Vec2::new(w, 15.0), Sense::hover());
                ui.painter().text(r.left_center(), Align2::LEFT_CENTER, k, font(12.0), MUTED);
                ui.painter().text(Pos2::new(r.left() + 104.0, r.center().y), Align2::LEFT_CENTER, what, font(12.0), FAINT);
            }
            ui.add_space(6.0);
            new_button(app, ui, w);
        });
    });
}

fn clip_settings(app: &mut App, ui: &mut Ui) {
    let ed = &mut app.ed;
    let rec = ed.recording();
    let clip = ed.active.and_then(|id| ed.doc.find(id)).map(|c| c.1.clone());
    title(ui, "Morceau");
    let name = clip.as_ref().map(|c| file_name(&ed.sources[c.src].path)).unwrap_or_else(|| "Clique sur un morceau pour le régler.".into());
    let name = elide(ui, &name, font(12.5), ui.available_width());
    ui.label(RichText::new(name).size(12.5).color(MUTED));
    let on = clip.is_some() && !rec;
    let mut c = clip.clone().unwrap_or_else(|| Clip::new(0, 0.0, 1.0, 0.0));
    let sec = |v: f64| if v == 0.0 { "aucun".to_string() } else { format!("{v:.1} s").replace('.', ",") };
    let max = (c.len / 2.0).clamp(0.1, 5.0);
    let mut ch = setting(ui, "Volume", &mut c.gain, (-24.0, 12.0, 0.5), on, |v| format!("{v:+.1} dB").replace('.', ",").replace('-', "−"));
    ch |= setting(ui, "Fondu au début", &mut c.fade_in, (0.0, max, 0.1), on, sec);
    ch |= setting(ui, "Fondu à la fin", &mut c.fade_out, (0.0, max, 0.1), on, sec);
    if ch {
        let before = ed.doc.clone();
        let fresh = ed.slid.elapsed() > Duration::from_millis(800);
        ed.slid = Instant::now();
        if let Some(x) = ed.doc.clip_mut(c.id) {
            *x = c;
        }
        if fresh {
            ed.commit(before);
        } else {
            ed.changed();
        }
    }
    let t = ed.track;
    let gaps = ed.doc.tracks[t].clips.windows(2).any(|w| w[1].at - w[0].end() > 1e-4) || ed.doc.tracks[t].clips.first().is_some_and(|c| c.at > 1e-4);
    let size = Vec2::new(ui.available_width(), 32.0);
    if theme::button(ui, size, Btn::Normal, &format!("Enlever les trous de la piste {}", t + 1), "", gaps && !rec, font(13.0)).on_hover_text("Rapproche les morceaux pour qu'ils se suivent").clicked() {
        let before = ed.doc.clone();
        ed.doc.close_gaps(t);
        ed.sel = None;
        ed.commit(before);
    }
}

fn rush_box(app: &mut App, ui: &mut Ui, w: f32) {
    title(ui, "Ajouter un rush");
    let ready = app.view.as_ref().filter(|v| v.playback.is_some()).and_then(|v| v.info.as_ref()).map(|i| file_name(&i.path));
    let text = match &ready {
        Some(n) => format!("{n}, à la fin de la piste {}", app.ed.track + 1),
        None => "Choisis un rush dans la liste de gauche.".into(),
    };
    let text = elide(ui, &text, font(12.5), w);
    ui.label(RichText::new(text).size(12.5).color(MUTED));
    let on = ready.is_some() && !app.ed.recording();
    let mut add = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let size = Vec2::new((w - 6.0) / 2.0, 34.0);
        if theme::button(ui, size, Btn::Normal, "Déjà coupé", "", on, font(13.0)).on_hover_text("Sans les silences, « euh » et respirations que CrispTrim enlève").clicked() {
            add = Some(true);
        }
        if theme::button(ui, size, Btn::Normal, "En entier", "", on, font(13.0)).clicked() {
            add = Some(false);
        }
    });
    if let Some(cuts) = add {
        app.ed_add_rush(cuts);
    }
}

fn mic(app: &mut App, ui: &mut Ui, w: f32) {
    title(ui, "Micro");
    let rec = app.ed.recording();
    if let Some((r, ..)) = &app.ed.rec {
        // niveau en direct
        let db = 20.0 * r.level().max(1e-5).log10();
        let (b, _) = ui.allocate_exact_size(Vec2::new(w, 10.0), Sense::hover());
        let f = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let c = if db > -1.0 { DANGER } else { theme::OK };
        ui.painter().rect_filled(b, CornerRadius::same(4), PANEL3);
        ui.painter().rect_filled(Rect::from_min_size(b.min, Vec2::new(b.width() * f, b.height())), CornerRadius::same(4), c);
        debug_assert!(r.state() == State::Recording);
        return;
    }
    let mut prefs: RecPrefs = app.rec_prefs.clone();
    let cur = elide(ui, prefs.device.as_deref().unwrap_or("Micro par défaut"), font(13.0), w - 40.0);
    ui.add_enabled_ui(!rec, |ui| {
        ui.spacing_mut().interact_size.y = 32.0;
        egui::ComboBox::from_id_salt("ed-mic").selected_text(RichText::new(cur).size(13.0)).width(w).show_ui(ui, |ui| {
            ui.selectable_value(&mut prefs.device, None, "Micro par défaut");
            for d in app.mics.get_or_insert_with(record::devices).iter() {
                ui.selectable_value(&mut prefs.device, Some(d.clone()), d);
            }
        });
    });
    if prefs.device != app.rec_prefs.device {
        app.rec_prefs = prefs;
        app.save_ui_state();
    }
}

fn export_box(app: &mut App, ui: &mut Ui, w: f32) {
    title(ui, "Exporter le son du montage");
    let busy = app.ed.render.is_some();
    let on = !app.ed.is_empty() && !app.ed.recording() && !busy;
    let mut fmt = app.audio_fmt;
    let mut go = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.spacing_mut().interact_size.y = 34.0;
        let label = if busy { "Rendu…" } else { "Exporter" };
        if theme::button(ui, Vec2::new(w - 88.0, 34.0), Btn::Primary, label, "", on, font(13.5)).clicked() {
            go = Some(Then::File);
        }
        egui::ComboBox::from_id_salt("ed-fmt").selected_text(fmt.ext().to_uppercase()).width(80.0).show_ui(ui, |ui| {
            for f in AudioFormat::ALL {
                ui.selectable_value(&mut fmt, f, f.ext().to_uppercase());
            }
        });
    });
    if fmt != app.audio_fmt {
        app.audio_fmt = fmt;
        app.save_ui_state();
    }
    if theme::button(ui, Vec2::new(w, 34.0), Btn::Normal, "Envoyer dans les rushes", "", on, font(13.0))
        .on_hover_text("Crée un WAV du montage et y cherche les silences, « euh » et respirations")
        .clicked()
    {
        go = Some(Then::Rush);
    }
    if let Some(p) = app.ed.last_file.clone() {
        let name = elide(ui, &file_name(&p), font(12.0), w - 10.0);
        if ui.link(RichText::new(name).size(12.0).color(ACCENT2)).on_hover_text("Montrer dans le dossier").clicked() {
            reveal(&p.display().to_string());
        }
    }
    if let Some(t) = go {
        app.ed_render(t);
    }
}

fn new_button(app: &mut App, ui: &mut Ui, w: f32) {
    let ed = &mut app.ed;
    if ed.confirm_new.is_some_and(|t| t.elapsed() > Duration::from_secs(4)) {
        ed.confirm_new = None;
    }
    let label = if ed.confirm_new.is_some() { "Vider le montage ?" } else { "Nouveau montage" };
    let on = !ed.recording() && (!ed.is_empty() || ed.doc.tracks.len() > 1);
    if theme::button(ui, Vec2::new(w, 32.0), Btn::Ghost, label, "", on, font(12.5)).on_hover_text("Tes fichiers ne sont pas supprimés").clicked() {
        if ed.confirm_new.take().is_some() {
            let before = std::mem::take(&mut ed.doc);
            ed.sel = None;
            ed.cursor = 0.0;
            ed.fit = true;
            ed.commit(before);
        } else {
            ed.confirm_new = Some(Instant::now());
        }
    }
}
