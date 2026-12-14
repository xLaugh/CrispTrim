## CrispTrim 0.4.0 : enregistrer, refaire, monter

- **Enregistrement au micro** : bouton « Enregistrer », avec choix du micro et niveau en direct. Phrase ratée ? Mets en
  pause, clique à l'endroit voulu et reprends. À la fin, l'enregistrement rejoint les rushes et l'analyse démarre.
- **Refaire un passage** : sur un rush audio ou vidéo, choisis une phrase et redis-la au micro. La prise est mise au
  volume du rush, et un nouveau fichier « (reprise) » est créé ; l'original n'est pas touché.
- **Éditeur audio à pistes** : bouton « Éditeur ». Découpe ton rush en morceaux, déplace-les, copie-les, colle-les,
  enregistre au curseur, règle le volume et les fondus, sur 8 pistes au plus. Annuler et rétablir, montage gardé d'une
  ouverture à l'autre, export en WAV, MP3, FLAC ou M4A. L'éditeur monte le son seulement, pas l'image.

Si tu as déjà CrispTrim, « Nouvelle version disponible » > *Mettre à jour* suffit (sauf paquet `.deb` :
installe le nouveau). Sinon :

- **Windows** : `CrispTrim-Setup.exe` (installateur) ou `CrispTrim.exe` (portable). `crisptrim-gpu.exe` est
  téléchargé automatiquement sur les PC NVIDIA.
- **Linux** : `CrispTrim-x86_64.AppImage` (toutes distributions), `crisptrim_0.4.0_amd64.deb` ou
  `CrispTrim-linux-x86_64`. Il faut ffmpeg.
- **macOS** 11 ou plus récent : `CrispTrim-macOS.dmg`. Il faut ffmpeg (`brew install ffmpeg`). Au premier
  lancement, clic droit > *Ouvrir*. macOS demande l'accès au micro au premier enregistrement.
