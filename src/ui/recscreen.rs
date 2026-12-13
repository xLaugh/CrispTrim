//! Écran d'enregistrement : niveau du micro, forme d'onde en direct, pause et reprise à un endroit choisi.

use super::panels::{elide, in_rect};
use super::theme::{self, bfont, font, rgba, stroke, Btn, ACCENT2, BORDER, DANGER, FAINT, FILLER, MUTED, OK, PANEL, PANEL2, PANEL3, TEXT};
use super::timeline::fmt;
use super::{player, App};
use crate::engine::media::load_playback_audio;
use crate::engine::record::{self, Channels, Recorder, State, PEAK_DT};
use eframe::egui::{self, Align, Align2, Color32, CornerRadius, CursorIcon, Layout, Pos2, Rect, RichText, Sense, StrokeKind, Ui, Vec2};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Durée visible pendant l'enregistrement, et à l'ouverture de la pause.
const LIVE: f64 = 12.0;
const PAUSE_VIEW: f64 = 30.0;

/// Choix mémorisés d'une ouverture à l'autre.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RecPrefs {
    /// Aucun : micro par défaut du système.
    pub device: Option<String>,
    pub channels: Channels,
    pub dir: Option<PathBuf>,
}

impl Default for RecPrefs {
    fn default() -> Self {
        RecPrefs { device: None, channels: Channels::Mono, dir: None }
    }
}

impl RecPrefs {
    fn dir(&self) -> PathBuf {
        self.dir.clone().filter(|d| d.is_dir()).unwrap_or_else(record::default_dir)
    }
}

type Decoded = Result<Vec<i16>, String>;

pub struct RecScreen {
    rec: Option<Recorder>,
    /// Le micro a été débranché ou l'écriture a échoué : on peut seulement terminer.
    broken: bool,
    err: String,
    devices: Vec<String>,
    name: String,
    /// Où reprendre (secondes) ; aucun : à la fin.
    cursor: Option<f64>,
    /// Zone visible en pause : début, durée.
    view: (f64, f64),
    /// Décodage en cours pour l'écoute, et instant où la lancer.
    decoding: Option<(Receiver<Decoded>, f64)>,
    /// Le lecteur contient la prise actuelle.
    loaded: bool,
    level_db: f32,
    hold: (f32, Instant),
    confirm: Option<Instant>,
}

enum Act {
    None,
    Toggle,
    Listen,
    Finish,
    Discard,
    Close,
}

fn db(v: f32) -> f32 {
    20.0 * v.max(1e-5).log10()
}

impl RecScreen {
    fn new(prefs: &RecPrefs) -> RecScreen {
        let mut s = RecScreen {
            rec: None,
            broken: false,
            err: String::new(),
            devices: record::devices(),
            name: String::new(),
            cursor: None,
            view: (0.0, PAUSE_VIEW),
            decoding: None,
            loaded: false,
            level_db: -90.0,
            hold: (-90.0, Instant::now()),
            confirm: None,
        };
        s.open(prefs);
        s
    }

    fn open(&mut self, prefs: &RecPrefs) {
        self.rec = None; // libère d'abord le micro
        self.broken = false;
        self.err.clear();
        match Recorder::open(prefs.device.as_deref(), prefs.channels) {
            Ok(r) => self.rec = Some(r),
            Err(e) => self.err = e,
        }
    }

    fn state(&self) -> State {
        self.rec.as_ref().map(|r| r.state()).unwrap_or(State::Idle)
    }

    fn time(&self) -> f64 {
        self.rec.as_ref().map(|r| r.time()).unwrap_or(0.0)
    }

    /// Vrai pendant une prise (même en pause).
    pub fn in_take(&self) -> bool {
        self.state() != State::Idle
    }

    fn meter(&mut self, dt: f32) {
        let now = self.rec.as_ref().map(|r| db(r.level())).unwrap_or(-90.0);
        self.level_db = now.max(self.level_db - 40.0 * dt);
        if now >= self.hold.0 || self.hold.1.elapsed() > Duration::from_secs(3) {
            self.hold = (now, Instant::now());
        }
    }

    fn pause(&mut self) {
        if let Some(r) = &mut self.rec {
            r.pause();
        }
        let t = self.time();
        self.loaded = false;
        self.cursor = None;
        let span = t.clamp(1.0, PAUSE_VIEW);
        self.view = ((t - span).max(0.0), span);
    }
}

impl App {
    pub fn open_recorder(&mut self) {
        if self.rec.is_none() {
            self.player.pause();
            self.video.stop();
            self.rec = Some(RecScreen::new(&self.rec_prefs));
        }
    }

    pub fn in_take(&self) -> bool {
        self.rec.as_ref().is_some_and(|s| s.in_take())
    }

    pub fn close_recorder(&mut self) {
        if self.rec.take().is_none() {
            return;
        }
        // le lecteur contenait peut-être la prise : il reprend le rush affiché
        self.player.load(0.0, None);
        self.player_for = None;
    }

    /// Termine la prise en cours et renvoie son fichier. Appelé aussi à la fermeture de la fenêtre.
    pub fn finish_take(&mut self) -> Option<PathBuf> {
        let s = self.rec.as_mut()?;
        let r = s.rec.as_mut().filter(|r| r.state() != State::Idle)?;
        r.pause();
        let empty = r.time() <= 0.0;
        let res = r.finish();
        let path = r.path().to_path_buf();
        if empty {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        // le nom a pu être écrit pendant la prise
        let mut out = path.clone();
        if !s.name.trim().is_empty() {
            let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let wanted = record::free_path(&dir, &s.name);
            if std::fs::rename(&path, &wanted).is_ok() {
                out = wanted;
            }
        }
        if let Err(e) = res {
            self.toast(&format!("Enregistrement incomplet : {e}"), true);
        }
        Some(out)
    }

    /// Bouton rouge : enregistrer, mettre en pause, reprendre.
    fn rec_toggle(&mut self) {
        let dir = self.rec_prefs.dir();
        self.player.pause();
        let Some(s) = &mut self.rec else { return };
        s.confirm = None;
        s.decoding = None;
        if s.broken {
            return;
        }
        match s.state() {
            State::Recording => s.pause(),
            State::Paused => {
                let at = s.cursor.take();
                s.loaded = false;
                s.rec.as_mut().unwrap().resume(at);
            }
            State::Idle => {
                if s.rec.is_none() {
                    s.open(&self.rec_prefs);
                }
                let Some(r) = &mut s.rec else { return };
                match r.start(&record::free_path(&dir, "")) {
                    Ok(()) => s.err.clear(),
                    Err(e) => s.err = e,
                }
            }
        }
    }

    /// Écoute en pause. À l'arrêt, le curseur se place là où on s'est arrêté.
    fn rec_listen(&mut self) {
        let rate = self.player.rate();
        let playing = self.player.playing();
        let Some(s) = &mut self.rec else { return };
        if s.state() != State::Paused {
            return;
        }
        if playing {
            self.player.pause();
            s.cursor = Some(self.player.time());
            return;
        }
        let end = s.time();
        let from = s.cursor.unwrap_or(s.view.0).min(end);
        if s.loaded {
            self.player.seek(from);
            self.player.play();
        } else if s.decoding.is_none() {
            let (tx, rx) = channel();
            let path = s.rec.as_ref().unwrap().path().to_path_buf();
            let repaint = self.repaint.clone();
            std::thread::spawn(move || {
                let _ = tx.send(load_playback_audio(&path, rate, player::CHANNELS));
                repaint.request_repaint();
            });
            s.decoding = Some((rx, from));
        }
    }

    /// À chaque image : niveau, erreurs du micro, son décodé, raccourcis.
    pub fn rec_tick(&mut self, ctx: &egui::Context) {
        let Some(s) = &mut self.rec else { return };
        ctx.request_repaint_after(Duration::from_millis(16));
        s.meter(ctx.input(|i| i.stable_dt).min(0.1));
        if let Some(e) = s.rec.as_ref().and_then(|r| r.take_error()) {
            s.err = if s.in_take() { format!("{e} Ce qui est déjà enregistré est gardé.") } else { e };
            s.broken = true;
            if s.state() == State::Recording {
                s.pause();
            }
        }
        if let Some((rx, from)) = &s.decoding {
            let from = *from;
            if let Ok(r) = rx.try_recv() {
                s.decoding = None;
                match r {
                    Ok(b) => {
                        self.player.load(s.time(), Some(Arc::new(b)));
                        self.player.set_skips(&[]);
                        self.player_for = None;
                        s.loaded = true;
                        self.player.seek(from);
                        self.player.play();
                    }
                    Err(e) => s.err = format!("Écoute impossible : {e}"),
                }
            }
        }
        self.player.tick();
        if ctx.wants_keyboard_input() || self.modal != super::Modal::None {
            return;
        }
        let (r, space) = ctx.input(|i| (i.key_pressed(egui::Key::R) && i.modifiers.is_none(), i.key_pressed(egui::Key::Space)));
        if r {
            self.rec_toggle();
        } else if space {
            self.rec_listen();
        }
    }
}

// =========================================================================== dessin

pub fn show(app: &mut App, ui: &mut Ui, full: Rect) {
    let r = full.shrink(14.0);
    let top = Rect::from_min_size(r.min, Vec2::new(r.width(), 34.0));
    let opts = Rect::from_min_size(Pos2::new(r.left(), top.bottom() + 12.0), Vec2::new(r.width(), 34.0));
    let btns = Rect::from_min_max(Pos2::new(r.left(), r.bottom() - 112.0), r.max);
    let meter = Rect::from_min_size(Pos2::new(r.left(), btns.top() - 56.0), Vec2::new(r.width(), 44.0));
    let wave = Rect::from_min_max(Pos2::new(r.left(), opts.bottom() + 12.0), Pos2::new(r.right(), meter.top() - 12.0));
    let mut act = Act::None;
    header(app, ui, top, &mut act);
    options(app, ui, opts);
    waveform(app, ui, wave);
    level(app, ui, meter);
    buttons(app, ui, btns, &mut act);
    match act {
        Act::None => {}
        Act::Toggle => app.rec_toggle(),
        Act::Listen => app.rec_listen(),
        Act::Close => app.close_recorder(),
        Act::Finish => {
            let path = app.finish_take();
            app.close_recorder();
            if let Some(p) = path {
                app.add_paths(vec![p.clone()]);
                app.toast(&format!("Enregistré : {}", p.display()), false);
            }
        }
        Act::Discard => {
            app.player.pause();
            if let Some(s) = &mut app.rec {
                s.confirm = None;
                s.cursor = None;
                s.loaded = false;
                s.decoding = None;
                if let Some(r) = &mut s.rec {
                    let _ = r.finish();
                    let _ = std::fs::remove_file(r.path());
                }
                let prefs = app.rec_prefs.clone();
                s.open(&prefs); // repart d'un écran vide
            }
        }
    }
}

fn header(app: &mut App, ui: &mut Ui, r: Rect, act: &mut Act) {
    let s = app.rec.as_ref().unwrap();
    let (label, color) = match s.state() {
        State::Recording => ("Enregistrement en cours", DANGER),
        State::Paused => ("En pause", FILLER),
        State::Idle => ("Nouvel enregistrement", TEXT),
    };
    let p = ui.painter();
    let mut x = r.left();
    if s.state() == State::Recording {
        let t = ui.input(|i| i.time);
        p.circle_filled(Pos2::new(x + 6.0, r.center().y), 6.0, DANGER.gamma_multiply((0.65 + 0.35 * (t * 4.0).cos()) as f32));
        x += 22.0;
    }
    p.text(Pos2::new(x, r.center().y), Align2::LEFT_CENTER, label, bfont(17.0), color);
    if !s.in_take() {
        in_rect(ui, r, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Vec2::new(86.0, 34.0), Btn::Ghost, "Fermer", "", true, font(13.5)).clicked() {
                    *act = Act::Close;
                }
            });
        });
    }
}

fn options(app: &mut App, ui: &mut Ui, r: Rect) {
    let mut save = false;
    let mut reopen = false;
    let mut pick = false;
    let mut prefs = app.rec_prefs.clone();
    let s = app.rec.as_mut().unwrap();
    let idle = !s.in_take();
    in_rect(ui, r, |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.spacing_mut().interact_size.y = 32.0;
            ui.spacing_mut().button_padding.x = 10.0;
            let cw = (r.width() * 0.3).clamp(150.0, 320.0);
            ui.add_enabled_ui(idle, |ui| {
                let cur = prefs.device.clone().unwrap_or_else(|| "Micro par défaut".into());
                let cur = elide(ui, &cur, font(13.0), cw - 34.0);
                let combo = egui::ComboBox::from_id_salt("rec-device").selected_text(RichText::new(cur).size(13.0)).width(cw).show_ui(ui, |ui| {
                    reopen |= ui.selectable_value(&mut prefs.device, None, "Micro par défaut").changed();
                    for d in &s.devices {
                        reopen |= ui.selectable_value(&mut prefs.device, Some(d.clone()), d).changed();
                    }
                });
                if combo.response.on_hover_text("Micro").clicked() {
                    s.devices = record::devices(); // un micro a pu être branché entre-temps
                }
                if s.rec.as_ref().is_some_and(|r| r.inputs >= 2) {
                    let cur = Channels::ALL.iter().find(|c| c.0 == prefs.channels).map(|c| c.1).unwrap_or("Mono");
                    egui::ComboBox::from_id_salt("rec-ch")
                        .selected_text(RichText::new(cur).size(13.0))
                        .width(92.0)
                        .show_ui(ui, |ui| {
                            for (c, label) in Channels::ALL {
                                save |= ui.selectable_value(&mut prefs.channels, c, label).changed();
                            }
                        })
                        .response
                        .on_hover_text("Mono convient à une voix seule. Entrée 1 ou 2 : carte son avec un seul micro branché.");
                }
            });
            let dir = prefs.dir();
            let label = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string());
            let label = format!("Dossier : {}", elide(ui, &label, font(13.0), 110.0));
            let dw = theme::text_width(ui, &label, font(13.0)) + 26.0;
            ui.add(
                egui::TextEdit::singleline(&mut s.name)
                    .hint_text(RichText::new("Nom du fichier (facultatif)").color(FAINT))
                    .margin(egui::Margin::symmetric(10, 7))
                    .desired_width((ui.available_width() - dw - 34.0).max(80.0)),
            );
            pick = theme::button(ui, Vec2::new(dw, 32.0), Btn::Normal, &label, "", idle, font(13.0)).on_hover_text(dir.display().to_string()).clicked();
        });
    });
    if pick {
        if let Some(d) = rfd::FileDialog::new().set_title("Où ranger les enregistrements ?").set_directory(prefs.dir()).pick_folder() {
            prefs.dir = Some(d);
            save = true;
        }
    }
    if reopen {
        s.open(&prefs);
    } else if let Some(r) = &s.rec {
        r.set_channels(prefs.channels);
    }
    if reopen || save {
        app.rec_prefs = prefs;
        app.save_ui_state();
    }
}

fn waveform(app: &mut App, ui: &mut Ui, r: Rect) {
    let playing = app.player.playing();
    let play_t = app.player.time();
    let s = app.rec.as_mut().unwrap();
    let resp = ui.interact(r, egui::Id::new("rec-wave"), Sense::click_and_drag());
    let p = ui.painter().with_clip_rect(r);
    p.rect(r, CornerRadius::same(12), PANEL, stroke(1.0, BORDER), StrokeKind::Inside);
    let total = s.time();
    let mid = r.center().y - 8.0;
    if !s.in_take() {
        let (msg, color) = if s.err.is_empty() { ("Appuie sur le bouton rouge, ou sur la touche R.", MUTED) } else { (s.err.as_str(), DANGER) };
        let g = p.layout(msg.to_string(), font(14.0), color, r.width() - 60.0);
        p.galley(r.center() - g.size() / 2.0, g, color);
        return;
    }
    let paused = s.state() == State::Paused;
    if paused && resp.hovered() {
        let (zoom, scroll, hover) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta, i.pointer.hover_pos()));
        let (mut a, mut d) = s.view;
        if zoom != 1.0 {
            let f = hover.map(|h| ((h.x - r.left()) / r.width()) as f64).unwrap_or(0.5);
            let t = a + f * d;
            d = (d / zoom as f64).clamp(1.0, total.max(1.0));
            a = t - f * d;
        } else if scroll != Vec2::ZERO {
            a -= (scroll.x + scroll.y) as f64 / r.width() as f64 * d;
        }
        s.view = (a.clamp(0.0, (total - d).max(0.0)), d);
    }
    if paused && playing && (play_t > s.view.0 + s.view.1 || play_t < s.view.0) {
        s.view.0 = play_t.clamp(0.0, (total - s.view.1).max(0.0));
    }
    let (start, span) = if paused { s.view } else { ((total - LIVE).max(0.0), LIVE) };
    let x_of = |t: f64| r.left() + ((t - start) / span) as f32 * r.width();

    // colonnes calées sur le temps, pour ne pas scintiller en défilant
    let col = ((span / PEAK_DT) / (r.width() as f64 / 3.0)).ceil().max(1.0) as usize;
    let half = (r.height() / 2.0 - 26.0).max(8.0);
    let px = (col as f64 * PEAK_DT / span) as f32 * r.width();
    {
        let peaks = s.rec.as_ref().unwrap().peaks();
        let first = (start / PEAK_DT) as usize / col * col;
        let last = (((start + span) / PEAK_DT) as usize).min(peaks.len());
        for i in (first..last).step_by(col) {
            let v = peaks[i..(i + col).min(peaks.len())].iter().fold(0.0f32, |m, x| m.max(*x));
            let t = i as f64 * PEAK_DT;
            let dropped = paused && s.cursor.is_some_and(|c| t >= c);
            let c = if v >= 0.99 { DANGER } else { ACCENT2 };
            let h = (v.sqrt() * half).max(1.0); // racine : les sons faibles restent visibles
            let x = x_of(t);
            let bar = Rect::from_min_max(Pos2::new(x, mid - h), Pos2::new(x + (px - 1.0).max(1.0), mid + h));
            p.rect_filled(bar, CornerRadius::ZERO, c.gamma_multiply(if dropped { 0.25 } else { 1.0 }));
        }
    }
    // graduations
    let step = [0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0, 300.0, 600.0].into_iter().find(|x| span / x <= 12.0).unwrap_or(1800.0);
    let mut t = (start / step).ceil() * step;
    while t <= start + span {
        let x = x_of(t);
        p.line_segment([Pos2::new(x, r.bottom() - 22.0), Pos2::new(x, r.bottom() - 17.0)], stroke(1.0, BORDER));
        p.text(Pos2::new(x + 4.0, r.bottom() - 11.0), Align2::LEFT_CENTER, fmt(t, step < 1.0), font(10.5), FAINT);
        t += step;
    }

    if !paused {
        let x = x_of(total).min(r.right() - 1.0);
        p.line_segment([Pos2::new(x, r.top() + 8.0), Pos2::new(x, r.bottom() - 24.0)], stroke(1.5, DANGER));
        return;
    }
    if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.clicked() || resp.dragged()) {
        let t = start + ((pos.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64 * span;
        // près du bord : la fin
        s.cursor = (x_of(total) - pos.x > 6.0 && t < total).then_some(t);
        if playing {
            app.player.pause();
        }
    }
    let s = app.rec.as_ref().unwrap();
    let cx = x_of(s.cursor.unwrap_or(total)).min(r.right() - 1.5);
    p.line_segment([Pos2::new(cx, r.top() + 8.0), Pos2::new(cx, r.bottom() - 24.0)], stroke(2.0, DANGER));
    if app.player.playing() {
        let x = x_of(play_t);
        p.line_segment([Pos2::new(x, r.top() + 8.0), Pos2::new(x, r.bottom() - 24.0)], stroke(1.5, Color32::WHITE));
    }
    let (msg, color) = match (&s.err, s.cursor) {
        (e, _) if !e.is_empty() => (e.clone(), DANGER),
        (_, Some(c)) => (format!("Reprendre ici efface la suite ({} s).", format!("{:.1}", total - c).replace('.', ",")), FILLER),
        _ => ("Phrase ratée ? Clique juste avant, puis reprends.".into(), MUTED),
    };
    let g = p.layout(msg, font(12.5), color, r.width() - 40.0);
    let at = Pos2::new(r.left() + 12.0, r.top() + 10.0);
    p.rect_filled(Rect::from_min_size(at, g.size()).expand2(Vec2::new(7.0, 4.0)), CornerRadius::same(6), rgba(11, 13, 18, 0.88));
    p.galley(at, g, color);
    resp.on_hover_cursor(CursorIcon::Text);
}

fn level(app: &App, ui: &mut Ui, r: Rect) {
    let s = app.rec.as_ref().unwrap();
    let p = ui.painter();
    let bar = Rect::from_min_size(Pos2::new(r.left(), r.top() + 4.0), Vec2::new(r.width(), 10.0));
    let x_of = |db: f32| bar.left() + ((db + 60.0) / 60.0).clamp(0.0, 1.0) * bar.width();
    p.rect_filled(bar, CornerRadius::same(4), PANEL3);
    for (from, to, c) in [(-60.0, -12.0, OK), (-12.0, -3.0, FILLER), (-3.0, 0.0, DANGER)] {
        if s.level_db > from {
            p.rect_filled(Rect::from_min_max(Pos2::new(x_of(from), bar.top()), Pos2::new(x_of(s.level_db.min(to)), bar.bottom())), CornerRadius::ZERO, c);
        }
    }
    if s.hold.0 > -60.0 {
        let x = x_of(s.hold.0).min(bar.right() - 2.0);
        p.line_segment([Pos2::new(x, bar.top() - 2.0), Pos2::new(x, bar.bottom() + 2.0)], stroke(2.0, TEXT));
    }
    let y = bar.bottom() + 14.0;
    for d in [-36.0, -24.0, -12.0, -3.0f32] {
        p.text(Pos2::new(x_of(d), y), Align2::CENTER_CENTER, format!("{d:.0}").replace('-', "−"), font(10.5), FAINT);
    }
    let (msg, color) = match s.hold.0 {
        _ if s.rec.is_none() || s.broken => ("", MUTED),
        h if h < -50.0 => ("Parle pour régler le niveau", MUTED),
        h if h < -24.0 => ("Un peu faible", FILLER),
        h if h < -1.0 => ("Bon niveau", OK),
        _ => ("Ça sature : baisse le micro", DANGER),
    };
    p.text(Pos2::new(r.left(), y), Align2::LEFT_CENTER, msg, font(12.0), color);
}

fn buttons(app: &mut App, ui: &mut Ui, r: Rect, act: &mut Act) {
    let playing = app.player.playing();
    let s = app.rec.as_mut().unwrap();
    let state = s.state();
    let c = Pos2::new(r.center().x, r.top() + 38.0);
    let enabled = !s.broken || state == State::Idle;
    let resp = ui.interact(Rect::from_center_size(c, Vec2::splat(68.0)), egui::Id::new("rec-button"), if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    let fade = if enabled { 1.0 } else { 0.35 };
    p.circle(c, 34.0, if resp.hovered() && enabled { PANEL3 } else { PANEL2 }, stroke(2.0, DANGER.gamma_multiply(if resp.has_focus() { 1.0 } else { 0.55 * fade })));
    if state == State::Recording {
        for dx in [-7.0, 7.0] {
            p.rect_filled(Rect::from_center_size(c + Vec2::new(dx, 0.0), Vec2::new(7.0, 24.0)), CornerRadius::same(2), DANGER);
        }
    } else {
        p.circle_filled(c, 20.0, DANGER.gamma_multiply(fade));
    }
    let label = match (state, s.cursor) {
        (State::Idle, _) => "Enregistrer".to_string(),
        (State::Recording, _) => "Pause".into(),
        (State::Paused, Some(t)) => format!("Reprendre à {}", fmt(t, true).replace('.', ",")),
        (State::Paused, None) => "Continuer".into(),
    };
    p.text(Pos2::new(c.x, r.top() + 88.0), Align2::CENTER_CENTER, label, bfont(13.5), TEXT.gamma_multiply(fade));
    if enabled && resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Touche R").clicked() {
        *act = Act::Toggle;
    }

    // temps, à gauche
    let t = if playing { app.player.time() } else { s.time() };
    p.text(Pos2::new(r.left(), r.top() + 30.0), Align2::LEFT_CENTER, fmt(t, true).replace('.', ","), bfont(30.0), if s.in_take() { TEXT } else { FAINT });
    if let Some(rec) = &s.rec {
        let khz = format!("{}", rec.rate as f64 / 1000.0).replace('.', ",");
        p.text(Pos2::new(r.left(), r.top() + 60.0), Align2::LEFT_CENTER, format!("WAV 24 bits, {khz} kHz"), font(11.5), FAINT);
    }
    if state == State::Idle {
        return;
    }
    if state == State::Paused {
        let br = Rect::from_min_size(Pos2::new(c.x - 34.0 - 22.0 - 112.0, c.y - 19.0), Vec2::new(112.0, 38.0));
        in_rect(ui, br, |ui| {
            let label = if s.decoding.is_some() { "Chargement…" } else if playing { "Arrêter" } else { "Écouter" };
            if theme::button(ui, br.size(), Btn::Normal, label, "", s.decoding.is_none(), font(13.5)).on_hover_text("Espace").clicked() {
                *act = Act::Listen;
            }
        });
    }
    if s.confirm.is_some_and(|t| t.elapsed() > Duration::from_secs(4)) {
        s.confirm = None;
    }
    let col = Rect::from_min_size(Pos2::new(r.right() - 170.0, r.top()), Vec2::new(170.0, 90.0));
    in_rect(ui, col, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        if theme::button(ui, Vec2::new(170.0, 40.0), Btn::Primary, "Terminer", "", true, font(14.0)).on_hover_text("Enregistre le fichier et prépare les coupes").clicked() {
            *act = Act::Finish;
        }
        let label = if s.confirm.is_some() { "Vraiment supprimer ?" } else { "Supprimer" };
        if theme::button(ui, Vec2::new(170.0, 34.0), Btn::Ghost, label, "", true, font(13.0)).clicked() {
            if s.confirm.is_some() {
                *act = Act::Discard;
            } else {
                s.confirm = Some(Instant::now());
            }
        }
    });
}
