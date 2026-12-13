## CrispTrim 0.3.4 : une coupe plus propre

- **Fins de mots gardées** : le « s » de « passe », le « f » de « neuf » ou le « t » de « net » ne sont plus
  pris pour une respiration et coupés.
- **Respirations et bruits de bouche mieux trouvés** : les petits sons isolés entre les mots (souffles, clics,
  salive) sont coupés, même très courts ou graves.
- **Reprises** : « tu tapes ton mot de passe et ton mot de passe part… » n'est plus pris pour une phrase ratée.
- **Export audio plus précis** : pour un fichier sans image, la coupe se fait au millième de seconde au lieu de
  40 ms. Un fondu de 4 ms à chaque raccord évite les claquements (audio et vidéo).
- **Réglages mémorisés** d'une ouverture à l'autre, avec le format audio choisi. Le seuil de silence reste
  automatique. Le silence minimum descend maintenant à 0,1 s.

Si tu as déjà CrispTrim, « Nouvelle version disponible » > *Mettre à jour* suffit (sauf paquet `.deb` :
installe le nouveau). Sinon :

- **Windows** : `CrispTrim-Setup.exe` (installateur) ou `CrispTrim.exe` (portable). `crisptrim-gpu.exe` est
  téléchargé automatiquement sur les PC NVIDIA.
- **Linux** : `CrispTrim-x86_64.AppImage` (toutes distributions), `crisptrim_0.3.4_amd64.deb` ou
  `CrispTrim-linux-x86_64`. Il faut ffmpeg.
- **macOS** 11 ou plus récent : `CrispTrim-macOS.dmg`. Il faut ffmpeg (`brew install ffmpeg`). Au premier
  lancement, clic droit > *Ouvrir*.
