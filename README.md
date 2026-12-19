# PerfOverlay

Overlay de monitoring système **ultra-léger** pour Windows 10 / 11, écrit en Rust.
Il affiche FPS, frametime, CPU, GPU, RAM, VRAM, réseau et audio par-dessus le jeu, sans faire chuter les FPS.

![Aperçu des 3 presets](docs/apercu.png)

*Rendu réel du code d'interface, avec des données de démonstration : en haut le mode **Barre** ; à gauche le mode **Complet** ; à droite le mode **Discret**, puis le mode Complet **déverrouillé** (cadre bleu = déplaçable).*

## Ce qu'il mesure

| Métrique | Source | Droits |
|---|---|---|
| FPS instantanés, AVG, Min, Max, 1 % Low, frametime (+ graphe) | ETW `Microsoft-Windows-DXGI` / `D3D9`, événements `Present_Start` / `Present_Stop` appariés (même principe que PresentMon) | admin **ou** groupe *Utilisateurs du journal de performances* |
| Charge CPU globale et par cœur, fréquence effective | PDH `Processor Information` (comme le Gestionnaire des tâches) | aucun |
| Température CPU | HWiNFO (mémoire partagée) ou LibreHardwareMonitor (serveur web local) s'ils tournent | aucun pour PerfOverlay |
| GPU NVIDIA : charge, température, fréquence, VRAM | NVML (`nvml.dll` du pilote, chargée dynamiquement) | aucun |
| GPU AMD / Intel : charge, VRAM, température, fréquence | PDH `GPU Engine` / `GPU Adapter Memory` + `D3DKMTQueryAdapterInfo` | aucun |
| RAM | `GlobalMemoryStatusEx` | aucun |
| Ping, débit ↓/↑ | `IcmpSendEcho` + `GetIfEntry2` de l'interface active | aucun |
| Période audio, fréquence d'échantillonnage | WASAPI `GetDevicePeriod` / `GetMixFormat` | aucun |

Si une source est absente, la valeur affiche `--` : aucun plantage, aucune boîte de dialogue.

## Installation (zip)

1. Extraire `PerfOverlay-vX.Y.Z-win64.zip` n'importe où : on obtient un dossier `PerfOverlay\` (à placer dans un dossier inscriptible : la config est sauvegardée à côté de l'exe).
2. Lancer `perfoverlay.exe`. L'icône de la zone de notification donne accès au menu (clic droit) et permet d'afficher ou masquer l'overlay (double-clic).
3. **FPS** : il faut les droits ETW une fois pour toutes. Faire un clic droit sur `outils\autoriser-fps.ps1`, puis *Exécuter avec PowerShell*, puis fermer et rouvrir la session Windows. Vérifier ensuite que la commande suivante affiche une ligne :
   ```bat
   whoami /groups | findstr S-1-5-32-559
   ```
4. **Température CPU** (optionnel) : lancer HWiNFO avec *Shared Memory Support* coché, ou LibreHardwareMonitor avec *Options → Remote Web Server → Run*.

### Raccourcis par défaut

| Raccourci | Action |
|---|---|
| `Ctrl+Shift+F9` | Afficher / masquer |
| `Ctrl+Shift+F10` | Verrouiller (clics traversants) / déverrouiller (glisser-déposer) |
| `Ctrl+Shift+F11` | Preset suivant : Discret → Complet → Barre |
| `Ctrl+Shift+F12` | Réinitialiser AVG / Min / Max / 1 % Low |
| `Ctrl+Shift+PageUp` / `PageDown` | Opacité du fond +10 % / −10 % |

### Opacité

L'opacité ne s'applique qu'au **fond** : le texte et les graphes restent toujours 100 % opaques. Quand le fond devient très transparent (moins de ~40 %), une légère ombre est ajoutée sous le texte pour qu'il reste lisible sur n'importe quelle image de jeu.

Trois façons de la régler, toutes sauvegardées dans `config.toml` (`[theme] background_alpha`) :
- **Menu de l'icône** : *Opacité du fond*, de 100 % à « aucun (texte seul) », par pas de 10 %.
- **Raccourcis** : `Ctrl+Shift+PageUp` et `Ctrl+Shift+PageDown`, par pas de 10 %.
- **Molette** sur l'overlay déverrouillé (`Ctrl+Shift+F10`), par pas de 5 %.

### AVG / Min / Max / 1 % Low

Le menu de l'icône, sous *Stats FPS*, propose deux modes de calcul :
- **Fenêtre glissante** (10 s par défaut, `window_seconds = 10.0`) : les valeurs suivent les dernières secondes de jeu.
- **Depuis le dernier reset** (`window_seconds = 0.0`) : moyenne de toute la session, comme MSI Afterburner ou RTSS. On la remet à zéro avec `Ctrl+Shift+F12`.

Ils sont configurables dans `config.toml`, avec la syntaxe `"Ctrl+Shift+F9"`, `"Alt+F10"` ou `"Win+O"`. Évitez `Ctrl+Alt+...`, qui équivaut à AltGr sur un clavier AZERTY.

## Configuration

Le fichier `config.toml` est commenté. Il est **relu à chaud** (environ 1 s après l'enregistrement) et **sauvegardé automatiquement** quand on déplace l'overlay ou qu'on change de preset. La version par défaut est [`config/default.toml`](config/default.toml). Principales clés :

- `[general]` : `preset`, `locked`, `monitor` (0 = principal), `anchor` (`top-left`, `top-right`, `bottom-left`, `bottom-right` ou `custom`), `render_hz` (rafraîchissement de l'affichage), `metrics_interval_ms` (lecture des capteurs, indépendante du rendu), `debug_log` (journal détaillé : état des sondes, d'ETW et du rendu toutes les 10 s) ;
- `[fps]` : `window_seconds` (fenêtre glissante des stats), `target_process` (vide = jeu au premier plan) ;
- `[metrics]` : chaque métrique s'active ou se désactive, avec en plus `ping_host` ;
- `[theme]` : police, taille, couleurs `#RRGGBB`, opacité du fond (`background_alpha`), arrondi.

## Compiler

Prérequis sur Windows :
- [Rust](https://rustup.rs), toolchain stable MSVC ;
- *Visual Studio Build Tools*, charge de travail « Développement Desktop C++ ». Elle fournit le linker et le SDK Windows, dont `rc.exe` pour l'icône et le manifest.

```powershell
git clone <ce dépôt> perfoverlay
cd perfoverlay
powershell -ExecutionPolicy Bypass -File scripts\build_zip.ps1
```

Le script lance les tests, compile en release (`opt-level=3`, `lto`, `codegen-units=1`, `strip`, `panic=abort`) puis produit :

```
dist\PerfOverlay-v0.5.3-win64.zip         (dossier PerfOverlay\ : perfoverlay.exe, config.toml, LISEZMOI.txt, outils\autoriser-fps.ps1)
dist\PerfOverlay-v0.5.3-win64.zip.sha256
```

La CI GitHub Actions (`.github/workflows/build.yml`) fait la même chose sur `windows-latest`. Elle publie aussi une Release quand on pousse un tag `v*`.

Options du script : `-SkipTests` (sauter les tests), `-SkipBuild` (réempaqueter sans recompiler) et `-Target x86_64-pc-windows-gnu` (toolchain MinGW).

Pour itérer : `cargo run` lance une build de debug avec console et logs dans le terminal. `cargo build --profile profiling` produit une build optimisée avec symboles, pour WPA ou Superluminal.

## Valider l'impact CPU / RAM

Objectifs : < 1 % de CPU en fond et une RAM de l'ordre de la dizaine de Mo. À mesurer sur votre machine, jeu lancé :

```powershell
# RAM (working set et mémoire privée)
Get-Process perfoverlay | Select-Object Name,
  @{n='WorkingSet (Mo)';e={[math]::Round($_.WorkingSet64/1MB,1)}},
  @{n='Privée (Mo)';e={[math]::Round($_.PrivateMemorySize64/1MB,1)}}

# CPU moyen sur 60 s, en % de la machine entière (indépendant de la langue de Windows)
$p = Get-Process perfoverlay; $t0 = $p.TotalProcessorTime; Start-Sleep 60; $p.Refresh()
'{0:N3} %' -f ((($p.TotalProcessorTime - $t0).TotalSeconds / 60) / [Environment]::ProcessorCount * 100)
```

Pour aller plus loin : *Process Explorer* (onglet *Performance Graph*, colonne *Cycles Delta*) ou *Windows Performance Recorder* (profil *CPU usage*) analysé dans WPA. Pour mesurer l'impact sur le jeu, comparez les FPS avec et sans overlay, avec PresentMon ou CapFrameX, sur une même scène.

Leviers si besoin : baisser `render_hz` (5 suffit en mode Discret), monter `metrics_interval_ms`, désactiver `cpu_per_core` ou `load_graph`. Sur AMD/Intel, la charge GPU passe par les compteurs PDH `GPU Engine`, les plus coûteux à lire : désactivez `gpu` si vous n'en avez pas besoin.

## Dépannage

| Symptôme | Cause / solution |
|---|---|
| `FPS: droits ETW manquants` | Voir l'étape 3 de l'installation, ou lancer en administrateur. |
| FPS qui ne bougent plus ou AVG faux (v0.1.0) | Corrigé en v0.2.0. Les événements ETW arrivaient dans le désordre (un tampon par cœur CPU) et par paquets d'1 s, ce qui faisait perdre des images. Ils sont maintenant livrés dans l'ordre toutes les 100 ms. |
| FPS bloqués après une pause du jeu (v0.2.0) | Corrigé en v0.3.0. Beaucoup de jeux affichent le menu pause sur une seconde swapchain ; l'overlay restait accroché à celle-ci après la reprise. Il suit maintenant la swapchain la plus active du jeu (bascule en moins d'une seconde). Si `target_process` est vide, revenez bien sur la fenêtre du jeu (premier plan). |
| `FPS: aucun rendu détecté` | Le jeu n'est pas au premier plan, est en pause ou minimisé ; ou c'est un jeu Vulkan/OpenGL qui ne présente pas via DXGI. NVIDIA : *Méthode de présentation Vulkan/OpenGL → Préférer superposé sur DXGI*. Sinon, forcer `target_process = "jeu.exe"`. |
| Valeurs figées au bout d'un moment (≤ v0.4.0) | Corrigé en v0.5.0, voir *Robustesse* plus bas. Chaque sonde tourne dans son thread, sous chien de garde : une valeur qui n'est plus mesurée s'affiche `--` au lieu de rester figée, et la sonde se réinitialise seule. Pour enquêter : `debug_log = true`, puis lire `perfoverlay.log`. |
| FPS absents ou faux avec un launcher (Hytale…) | Depuis la v0.5.0, l'overlay mesure le processus qui dessine vraiment : la fenêtre au premier plan, ou un de ses processus enfants. Sinon, forcer `target_process = "NomDuJeu.exe"` (nom visible dans le Gestionnaire des tâches, onglet *Détails*). |
| FPS qui sautent (ex. 60 ↔ 120) alors que le compteur du jeu est stable (≤ v0.5.1) | Corrigé en v0.5.2. Chaque appel `Present()` était compté comme une image, y compris ceux qui échouent puis sont réessayés aussitôt (`DO_NOT_WAIT` → `WAS_STILL_DRAWING`), ceux qui n'affichent rien (fenêtre occultée, changement de mode) et ceux qu'un runtime appelle depuis un autre (D3D9 → DXGI, OpenGL/Vulkan via DXGI). Une image n'est maintenant comptée qu'au `Present_Stop` réussi du `Present` le plus externe. Les FPS instantanés portent sur la dernière seconde et les chiffres sont rafraîchis 4 fois par seconde. Avec `debug_log = true`, le journal compte les Present écartés. |
| FPS qui sautent seulement en mouvement (déplacement, caméra) (≤ v0.5.2) | Corrigé en v0.5.3. Certains jeux présentent sur une 2e swapchain (interface, mini-carte…) qui ne dessine que pendant les déplacements. Dès que le jeu ralentissait un peu, l'overlay basculait sur elle, puis revenait : l'affichage alternait entre deux cadences. Une autre swapchain ne prend maintenant la main que si elle domine pendant 1,5 s sans interruption, ou si la principale se tait (menu pause, swapchain recréée). Avec `debug_log = true`, le journal liste chaque seconde les Present/s de chaque swapchain et celle qui est mesurée. |
| Overlay figé, ne se met à jour qu'en appuyant sur un raccourci (≤ v0.5.0) | Corrigé en v0.5.1. Le rendu dépendait uniquement de `WM_TIMER`, message de plus basse priorité que Windows peut retarder pour un processus en arrière-plan (bridage d'énergie / EcoQoS de Windows 11) ; un raccourci, lui, redessine directement. Le rendu est maintenant cadencé par la boucle principale, le processus est exclu du bridage, et chaque mise à jour fixe explicitement position et taille. Avec `debug_log = true`, le journal indique les ticks/s réels. |
| Min / 1 % Low qui s'effondrent après un Alt-Tab (≤ v0.3.0) | Corrigé en v0.4.0 : le temps passé hors du jeu n'est plus compté comme une image. Un Alt-Tab bref (moins de 2 s sur une autre application qui affiche des images) ne remet plus AVG / Min / Max / 1 % Low à zéro. |
| Overlay invisible en jeu | Plein écran exclusif « véritable » : passer le jeu en *fenêtré sans bordure*. En borderless, l'overlay se remet au premier plan dès que le jeu prend le focus. |
| Réglages perdus / `config.toml.bak` apparu | `config.toml` contenait une erreur. Depuis la v0.4.0, seules les valeurs invalides reprennent leur valeur par défaut (voir `perfoverlay.log`). Si le fichier est illisible, l'original est copié en `config.toml.bak` avant d'être réécrit. |
| Température CPU `--` | HWiNFO (*Shared Memory Support*) ou LibreHardwareMonitor (*Remote Web Server*) ne tourne pas. Si le libellé du capteur est inhabituel, le renseigner dans `cpu_temp_label`. |
| Température GPU AMD/Intel `--` | Le pilote n'expose pas `ADAPTERPERFDATA` (WDDM < 2.4 ou pilote ancien). |
| Un raccourci ne marche pas | Il est déjà pris par une autre application : voir `perfoverlay.log`, puis en changer dans `config.toml`. |
| Impossible de cliquer dans le jeu | L'overlay est déverrouillé (cadre bleu) : `Ctrl+Shift+F10`. |
| L'overlay a disparu | Menu de l'icône → *Afficher*, ou `Ctrl+Shift+F9`. Pour repartir de zéro, supprimer `config.toml`. |

Le journal `perfoverlay.log`, à côté de `config.toml`, indique les sources détectées : GPU, capteurs, ETW, police.

## Architecture

```
src/
├─ main.rs            instance unique, logs, lancement
├─ window.rs          fenêtre layered Win32, boucle de messages, mise en page, glisser-déposer, multi-écrans, DPI
├─ hotkeys.rs         RegisterHotKey (pas de hook clavier)
├─ tray.rs            icône + menu de la zone de notification
├─ config.rs          serde/TOML, validation, gabarit commenté, sauvegarde atomique
├─ shared.rs          Snapshot (Copy, taille fixe), FrameSample, atomiques partagés
├─ stats.rs           fenêtre glissante AVG/Min/Max/1% Low, choix du processus qui dessine, sans allocation
├─ watchdog.rs        sondes isolées + chien de garde (blocage, erreurs, valeurs périmées), testé
├─ parse.rs           raccourcis, couleurs, JSON LHM (portable, testé)
├─ util.rs            UTF-16, QPC
├─ metrics/
│  ├─ mod.rs          collecteur-superviseur (aucun appel bloquant), processus cible + famille, config.toml
│  ├─ probe.rs        sondes CPU / GPU / température / réseau / audio, une par thread
│  ├─ fps_etw.rs      session ETW temps réel (consommateur natif, sans dépendance)
│  ├─ cpu.rs  memory.rs  pdh.rs
│  ├─ gpu/{mod,nvml,generic}.rs
│  ├─ sensors.rs      HWiNFO / LibreHardwareMonitor
│  ├─ network.rs      débit + thread ping
│  └─ audio.rs        WASAPI
├─ render/
│  ├─ canvas.rs       rasteriseur BGRA prémultiplié (rectangles, coins AA, courbes)
│  ├─ text.rs         atlas de glyphes fontdue pré-calculé
│  └─ mod.rs          Painter (dessin ou mesure), Theme
└─ ui/
   ├─ minimal.rs  full.rs  bar.rs     les 3 presets
   ├─ fmt.rs          formatage sur la pile (heapless)
   └─ mod.rs          View, dispatch, dimensionnement « pire cas »
```

**Capture FPS.** La session ETW utilise un tampon commun à tous les cœurs (`EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING`) : les événements arrivent dans l'ordre chronologique. Un *flush* toutes les 100 ms (`EVENT_TRACE_USE_MS_FLUSH_TIMER`) limite la latence. Seule la swapchain principale du jeu est comptée : les fenêtres secondaires (launcher, overlay intégré) ne doublent pas les FPS. Si la session est arrêtée par un autre outil, un chien de garde la relance.

**Threads.** Le thread *UI* dort sur `MsgWaitForMultipleObjectsEx` jusqu'au prochain message ou à la prochaine échéance de rendu (`render_hz`), puis appelle lui-même le tick : le rendu ne dépend pas de `WM_TIMER` (gardé seulement en secours pendant un menu ou un glisser). Le processus est exclu du bridage d'énergie de Windows 11 et le thread UI tourne en priorité « au-dessus de la normale ». Le *collecteur* supervise les sondes (une par thread) et publie un `Snapshot` par triple buffer, sans verrou. Le thread *ETW* pousse les `Present()` de tous les processus dans un ring SPSC `rtrb` de 16 384 entrées, pré-alloué. Le thread *ping* est isolé, car `IcmpSendEcho` est bloquant.

**Robustesse (v0.5.0).** Aucune valeur ne peut rester figée sans le signaler :
- *Sondes isolées.* CPU, GPU, température, réseau et audio mesurent chacun dans leur propre thread. Le collecteur ne fait plus qu'assembler leurs résultats, il ne fait aucun appel bloquant.
- *Appel bloqué.* Un appel bloqué plus de 8 s (NVML pendant un reset du pilote, WASAPI pendant un changement de casque, PDH, LibreHardwareMonitor) fait abandonner le thread, et une sonde neuve démarre. Au-delà de 3 blocages en 10 min, la sonde est mise en pause 10 min.
- *Erreurs.* Après 5 s d'erreurs consécutives, la sonde recrée ses handles (requête PDH, NVML, COM, interface réseau).
- *Valeurs périmées.* Sans mesure réussie depuis environ 3 s, les valeurs de la sonde s'affichent `--`.
- *ETW.* La session est recréée si elle s'arrête, ou si elle devient muette alors que le jeu affichait des FPS. Les événements perdus sont journalisés. L'arrêt de la session ne bloque jamais l'interface.
- *Affichage.* Il est redessiné au moins une fois par seconde, par la boucle principale (pas par `WM_TIMER`, voir v0.5.1). Un tick retardé de plus de 2 s est journalisé. Un échec d'`UpdateLayeredWindow` ou une surface perdue (changement de mode d'affichage) est réessayé, et la surface est recréée si besoin.

Chaque incident est noté dans `perfoverlay.log` : quelle sonde, depuis combien de secondes, dernière erreur et son horodatage.

**Zéro allocation dans la boucle de rendu.** Les pixels sont écrits directement dans la DIB, le texte est copié depuis l'atlas, les nombres sont formatés dans des `heapless::String`, et le 1 % Low est calculé par `select_nth_unstable` sur un buffer pré-alloué. La taille de la fenêtre est calculée une fois, sur des valeurs « pire cas » : la DIB n'est recréée qu'en cas de changement de preset, d'écran ou de police.

**Pourquoi pas egui/wgpu ?** Un overlay de jeu doit éviter un second contexte GPU (RAM, temps GPU, interactions avec la swapchain du jeu). Une fenêtre *layered* mise à jour quelques fois par seconde depuis le CPU coûte quelques dizaines de µs par rafraîchissement. Le binaire release fait moins d'1 Mo.

**Anti-cheat.** Aucune injection, aucun hook, aucun pilote. ETW et `RegisterHotKey` sont des API utilisateur standard.

## Tests

```bash
cargo test                         # tests portables (stats, config, parsing, rendu)
cargo test -- --ignored render_previews   # rendu des presets en images (voir ui/mod.rs)
```
