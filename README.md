# CrispTrim

Coupe automatiquement les **silences** et les **hésitations** (« euh », « hum »…) de tes rushes,
puis exporte une timeline pour **DaVinci Resolve**, **Final Cut Pro**, **Premiere Pro**, **Vegas Pro**, ou un MP4 monté, ou seulement l'audio monté (WAV, MP3, FLAC, M4A).
Tu peux aussi enregistrer au micro, refaire une phrase ratée et monter le son sur plusieurs pistes.
Tout tourne en local.

**Version 0.2 : CrispTrim est maintenant écrit en Rust** (fenêtre egui, son cpal, FFmpeg).
L'ancienne version Python reste disponible sur la branche [`python-old`](https://github.com/xLaugh/CrispTrim/tree/python-old).

![CrispTrim : timeline avec les silences hachurés et les hésitations en orange](docs/screenshot.png)

## Ce que ça fait

- **Enregistrement** : « Enregistrer » ouvre le micro (choix du micro, niveau en direct). Phrase ratée ? Mets en
  pause, clique juste avant sur la forme d'onde et reprends : la suite est remplacée, avec un fondu au raccord.
  « Terminer » range un WAV 24 bits dans ton dossier Musique (ou un autre) et prépare les coupes.
  Raccourcis : R (enregistrer, pause, reprendre), Espace (écouter).
- **Éditeur à pistes** (son seulement) : « Éditeur » ouvre le rush déjà coupé, en morceaux à déplacer (par leur
  bandeau), raccourcir ou rallonger (par un bord), séparer, copier et coller, sur 8 pistes au plus. Volume et fondus par
  morceau, enregistrement au curseur, annuler / rétablir. Le montage est gardé d'une ouverture à l'autre et les fichiers
  d'origine ne sont jamais modifiés. Export en WAV, MP3, FLAC ou M4A, ou renvoi dans les rushes.
  Raccourcis : S (séparer), Suppr (supprimer et rapprocher), Ctrl + L (silence), Ctrl + X, C, V, Z, Y.
- **Refaire un passage** : sur n'importe quel rush, clique sur une phrase de la timeline (ou glisse sur le passage) et
  redis-la. Le texte d'origine s'affiche, le volume est accordé au rush et les raccords sont fondus. Le résultat est un
  nouveau fichier « nom (reprise) » ; l'original n'est jamais modifié. En vidéo, l'image ne bouge pas : la prise doit
  tenir dans la place du passage.
- **Silences** : détectés sur l'énergie du son, avec un seuil automatique réglable.
- **Hésitations** : « euh », « heu », « hum », « mmh »… et bruits de bouche, repérés mot à mot par CrisperWhisper,
  transcrit directement en Rust ([candle](https://github.com/huggingface/candle)), avec l'avancement affiché.
  Le modèle se télécharge au premier fichier (turbo 1,6 Go sur processeur, large 3,1 Go sur carte graphique).
  Sur un PC NVIDIA (RTX 30 ou plus récent), CrispTrim télécharge aussi une fois son module carte graphique
  (bibliothèques NVIDIA comprises, ~700 Mo) : environ 6 fois plus rapide que le temps réel ;
  les transcriptions déjà faites par la version Python sont reprises telles quelles.
- **Reprises** (bêta) : quand tu rates le début d'une phrase et que tu recommences (« Donc la première c'est pour…
  Donc la première permet de… »), ou que tu bégaies (« on va on va »), la tentative ratée est coupée et la
  dernière gardée. Les répétitions voulues (« très très », « et vous allez copier, et vous allez coller ») restent.
- **Respirations et bruits de bouche** : un petit son isolé entre deux mots (souffle, clic, salive) est coupé,
  ou seulement atténué (−20 dB) pour garder un rythme naturel. Un son qui prolonge un mot est toujours gardé
  (le « s » de « passe », le « f » de « neuf »). Un filtre anti-claquements nettoie aussi le son monté, et chaque
  raccord a un mini-fondu de 4 ms.
- **Réglages mémorisés** d'une ouverture à l'autre (sauf le seuil de silence, propre à chaque enregistrement).
- **Aperçu monté** : la lecture saute les coupes. Chaque coupe s'écoute et se garde ou se recoupe d'un clic.
- **Exports**, créés à côté du rush (identiques à ceux de la version Python) :

  | Logiciel / format | Fichier | Import |
  |---|---|---|
  | DaVinci Resolve, Final Cut Pro | `.fcpxml` | *Fichier > Importer > Timeline* |
  | Premiere Pro | `.xml` | *Fichier > Importer* |
  | Vegas Pro | `.vegas.txt` | *Fichier > Importer > Fichier texte EDL* |
  | Vidéo montée | `.mp4` | NVENC si disponible |
  | Audio monté | `.wav` `.mp3` `.flac` `.m4a` | mêmes coupes, sans l'image (WAV 16 bits, MP3 320 kbit/s, FLAC, AAC 256 kbit/s) |
  | Sous-titres / texte | `.srt` / `.txt` | recalés sur le montage, sans les hésitations |

## Installation (Windows)

Deux possibilités, depuis la [dernière release](https://github.com/xLaugh/CrispTrim/releases/latest) :

- **`CrispTrim-Setup.exe`** (conseillé) : installe CrispTrim pour ton compte, sans droits administrateur, avec
  raccourcis (menu Démarrer, Bureau) et désinstallation dans *Paramètres > Applications*.
- **`CrispTrim.exe`** (portable) : un seul fichier, à lancer d'où tu veux, rien à installer.

Les deux se mettent à jour en un clic (« Nouvelle version disponible » > *Mettre à jour*). Le programme n'est
pas signé : au premier lancement, *Informations complémentaires > Exécuter quand même*.
FFmpeg est nécessaire (`winget install ffmpeg`) ; si l'ancienne version de CrispTrim est installée, son FFmpeg
est utilisé automatiquement.

## Installation (Linux)

Depuis la [dernière release](https://github.com/xLaugh/CrispTrim/releases/latest), pour un PC 64 bits (x86_64)
avec une distribution de 2022 ou plus récente (glibc 2.35+) :

- **`CrispTrim-x86_64.AppImage`** : toutes les distributions (Ubuntu, Fedora, Arch, openSUSE…).
  `chmod +x CrispTrim-x86_64.AppImage` puis double-clic. Se met à jour en un clic.
- **`crisptrim_X.Y.Z_amd64.deb`** : Debian, Ubuntu, Linux Mint, Pop!_OS… (`sudo apt install ./crisptrim_*.deb`,
  ffmpeg est installé avec). Pour mettre à jour, installe le nouveau paquet.
- **`CrispTrim-linux-x86_64`** : le programme seul, portable. Se met à jour en un clic.

Il faut FFmpeg (`sudo apt install ffmpeg`, `sudo dnf install ffmpeg`, `sudo pacman -S ffmpeg`…), ainsi que GTK 3
et ALSA, présents sur tous les bureaux courants. La transcription se fait sur le processeur.

## Installation (macOS)

**`CrispTrim-macOS.dmg`** depuis la [dernière release](https://github.com/xLaugh/CrispTrim/releases/latest) :
ouvre-le et glisse CrispTrim dans *Applications*. Fonctionne sur les Mac Apple Silicon (M1 et suivants) et Intel,
macOS 11 ou plus récent. Il faut FFmpeg : `brew install ffmpeg`. Au premier enregistrement, macOS demande
l'accès au micro.

L'appli n'est pas signée par Apple : au premier lancement, **clic droit > Ouvrir**, puis *Ouvrir*. Si macOS
indique qu'elle est endommagée : `xattr -dr com.apple.quarantine /Applications/CrispTrim.app`.
Elle se met à jour en un clic.

## Utilisation

1. **Glisse tes vidéos** dans la fenêtre (ou *Ajouter des rushes*).
2. La timeline montre la forme d'onde, les silences hachurés et les hésitations en orange.
3. Ajuste les réglages (seuil, silence minimum, marge) : la coupe se recalcule instantanément.
4. Onglet **Coupes** : écoute chaque coupe (▶) et décoche celles à garder. Onglet **Texte** : transcription cliquable.
5. Exporte vers ton logiciel de montage.

Pour aller plus loin : **Enregistrer** (en haut) pour une nouvelle prise au micro, **Refaire un passage** (sous le
lecteur) pour redire une phrase, **Éditeur** (en haut) pour déplacer et assembler des morceaux de son.

Raccourcis : Espace (lecture), P (aperçu monté), ← / → (coupe précédente / suivante), Ctrl + molette (zoom),
**Maj + glisser** sur la timeline (couper une zone à la main), Ctrl + Z (annuler la dernière coupe manuelle).

## Ligne de commande

Le même programme, avec des fichiers en arguments :

```bash
CrispTrim.exe rush.mp4
CrispTrim.exe rush1.mp4 rush2.mov --export fcpxml,premiere,vegas,mp4,srt -o montage/
CrispTrim.exe podcast.wav --export wav,mp3
CrispTrim.exe rush.mp4 --no-fillers
```

Réglages utiles : `--min-silence 0.5` (s), `--margin 0.15` (s), `--threshold-db -40` (sinon automatique),
`--extra-filler ben` (couper aussi ce mot), `--keep-noises` (garder bâillements, toux, souffles), `--keep-retakes` (garder les reprises), `--breaths cut|soften|keep` (respirations), `--no-declick`. `--help` pour tout voir.

## Développement

Prérequis : [Rust](https://rustup.rs/) (chaîne MSVC sous Windows) et FFmpeg dans le PATH.

```bash
git clone https://github.com/xLaugh/CrispTrim.git
cd CrispTrim
cargo test
cargo run --release
```

| Module | Rôle |
|---|---|
| `src/engine/media.rs` | ffprobe, décodage audio, vignettes |
| `src/engine/silence.rs` | zones sonores par énergie, seuil automatique |
| `src/engine/transcribe.rs` | transcriptions : cache, sinon CrisperWhisper en Rust |
| `src/engine/whisper/` | CrisperWhisper 2.0 en Rust : spectrogramme, modèle (candle), Viterbi mot à mot, fenêtres de 30 s |
| `src/engine/breaths.rs` | respirations entre les mots (voix, souffle, niveau) |
| `src/engine/retakes.rs` | reprises : phrase ratée puis recommencée, bégaiements |
| `src/engine/fillers.rs` | reconnaissance des hésitations françaises |
| `src/engine/cutter.rs` | segments gardés : parole + marges − hésitations, alignés sur les images |
| `src/engine/export.rs` | FCPXML 1.9, XML Premiere (xmeml v4), EDL texte Vegas Pro, MP4, audio monté, JSON |
| `src/engine/text.rs` | texte et sous-titres recalés sur le montage |
| `src/engine/gpu_worker.rs` | module carte graphique (`crisptrim-gpu.exe`, compilé avec `--features cuda`) |
| `src/engine/record.rs` | enregistrement au micro (cpal), WAV 24 bits écrit au fil de la prise |
| `src/engine/patch.rs` | « Refaire un passage » : prise accordée au rush et insérée avec des fondus |
| `src/engine/project.rs` | éditeur à pistes : morceaux, séparer, déplacer, coller, rendu du montage |
| `src/engine/updates.rs` | vérification des nouvelles versions (Releases GitHub) |
| `src/cli.rs` | ligne de commande |
| `src/ui/` | fenêtre : rushes, lecteur, timeline, coupes, transcription, export, enregistrement (`recscreen.rs`), éditeur (`editor.rs`) |

`MECHANICS.md` liste toutes les règles et valeurs (seuils, marges, formats).

**Publier une version** : change la version dans `Cargo.toml` (puis `cargo update -p crisptrim`) et
`installer/crisptrim.iss`, écris les notes dans `docs/release-vX.Y.Z.md`, commit, puis
`git tag -a vX.Y.Z -m "CrispTrim X.Y.Z" && git push origin main vX.Y.Z`. L'action GitHub teste, construit pour
Windows, Linux et macOS, et publie la release avec tous les fichiers.

## Feuille de route

- Éditeur : montage de l'image en plus du son

## Crédits

Créé par **[xLaugh](https://github.com/xLaugh)**.

- [CrisperWhisper 2.0](https://huggingface.co/nyrahealth) par Nyra Health : transcription mot à mot
  (code MIT ; **poids du modèle sous licence non commerciale**).
- [Whisper](https://github.com/openai/whisper) par OpenAI (MIT)
- [FFmpeg](https://ffmpeg.org/), [egui](https://github.com/emilk/egui), [cpal](https://github.com/RustAudio/cpal)

## Licence

CrispTrim est distribué sous licence **GNU GPL v3** : voir [LICENSE](LICENSE).
