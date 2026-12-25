# Architecture de hdg-disk

**hdg-disk** est un gestionnaire de stockage natif en Rust conçu pour Arch Linux, qui combine un parcours disque parallèle (`getdents64` + `statx`), une attribution par programme en 5 couches, un index persistant (`zstd` + `redb`), la gestion des volumes par UDisks2, une interface `egui`/`eframe` réactive et un helper privilégié isolé via D-Bus et Polkit.

## Vue d'ensemble et frontière de privilèges

```mermaid
flowchart LR
    subgraph User["Espace utilisateur (sans privilèges root)"]
        CLI["hdg-disk-cli (hdg-disk)"]
        GUI["hdg-disk-gui (eframe/egui)"]
        CORE["hdg-disk-core (scanner statx, arbre arène)"]
        SRC["hdg-disk-sources (pacman, 15 détecteurs, 5 couches, cleanup)"]
        IDX["hdg-disk-index (snapshots zstd, historique redb)"]
        VOL["hdg-disk-volumes (client UDisks2)"]
        CLI --> CORE
        CLI --> SRC
        CLI --> IDX
        CLI --> VOL
        GUI --> CORE
        GUI --> SRC
        GUI --> IDX
        GUI --> VOL
    end

    subgraph System["Service du système (root)"]
        UDISKS["UDisks2"]
    end

    subgraph Root["Helper privilégié restreint"]
        HELPER["hdg-disk-helper (root)"]
        POLKIT["Polkit (auth_admin_keep)"]
        FAN["fanotify (optionnel)"]
        HELPER --> POLKIT
        HELPER --> FAN
    end

    VOL -- "D-Bus org.freedesktop.UDisks2" --> UDISKS
    UDISKS --> POLKIT

    CLI -- "D-Bus io.github.hdg_zero.Disk" --> HELPER
    GUI -- "D-Bus io.github.hdg_zero.Disk" --> HELPER
    HELPER -- "Créateurs observés, filtrés par UID" --> CLI & GUI
```

Dans ce projet, seul `hdg-disk-helper` tourne avec privilèges root (activable à la demande via D-Bus). L'interface graphique et l'analyseur restent entièrement dans l'espace utilisateur.

## Découpage en crates

| Crate | Rôle | Privilèges |
| --- | --- | --- |
| `hdg-disk-core` | Scanner `statx` + `getdents64` (`crossbeam-deque`), repli `jwalk`, `io_uring` optionnel, arbre compact, `mountinfo`, diff, export `ncdu`, `/proc/*/fd` | Utilisateur |
| `hdg-disk-sources` | Base locale pacman (`/var/lib/pacman/local`), 15 détecteurs Arch + `open_deleted`, marqueurs de projet, résolution XDG, attribution 5 couches, `cgroups v2` / `/proc/<pid>/io`, catalogue de nettoyage sûr | Utilisateur |
| `hdg-disk-index` | Instantanés `postcard` + `zstd` (< 300 ms au démarrage), base transactionnelle `redb` (historique scans, répertoires, propriétaires) | Utilisateur |
| `hdg-disk-volumes` | Client UDisks2 : disques, volumes, montage, LUKS, éjection, santé SMART et NVMe, surveillance par signaux | Utilisateur |
| `hdg-disk-helper` | Service D-Bus `zbus` (`io.github.hdg_zero.Disk`) protégé par Polkit avec liste blanche fermée d'actions + démon `fanotify` optionnel | Root restreint |
| `hdg-disk-cli` | Binaire `hdg-disk` (`scan`, `sources`, `programs`, `growth`, `live`, `clean`, `open-deleted`, `volumes`, `mount`, `unmount`, `unlock`, `lock`, `eject`, `health`, `refresh-pacman-index`) | Utilisateur |
| `hdg-disk-gui` | Binaire `hdg-disk-gui` (`egui`/`eframe`, 0 % CPU au repos, 6 vues + treemap squarified + modale de confirmation + journal) | Utilisateur |

## Modèle mémoire de l'arbre (`ScanTree`)

- `nodes: Vec<Node>` avec indices `NodeId(u32)` (`<= 56` octets par nœud).
- `names: Vec<u8>` : arène d'octets contiguë évitant des millions de `String` sur le tas.
- Invariant structurel `parent < child` : permet l'agrégation ascendante en une seule passe inverse.
- Déduplication des liens durs via une table sharded `(dev, ino)` interrogée uniquement lorsque `stx_nlink > 1`.
- Un scan annulé rend une erreur, jamais un arbre partiel. La GUI garde alors les résultats précédents.
- L'export `ncdu` est écrit au fil du parcours, sans construire de JSON en mémoire. Chaque entrée porte sa taille propre, que `ncdu` additionne.
- Un point de montage est décrit par le dernier système monté dessus. Un point `autofs` en attente n'est pas déclenché (`AT_NO_AUTOMOUNT`).
- Mesure systématique de la taille allouée (`stx_blocks * 512`) à côté de la taille apparente (`stx_size`), essentielle pour les fichiers creux (`qcow2`, swapfiles).

## Attribution par programme en 5 couches

| Couche | Mécanisme | Confiance |
| --- | --- | --- |
| 1. Paquets | Lecture directe de `/var/lib/pacman/local/*/{desc,files}` | Certaine |
| 2. Sources connues | 15 détecteurs Arch (cargo, pacman, AUR, journald, coredump, Docker, Podman, Flatpak, snapper/qgroups, VM, navigateurs, corbeille…) | Certaine |
| 3. Marqueurs projet | `CACHEDIR.TAG`, `Cargo.toml`, `package.json`, `.git`, `pyproject.toml`, `go.mod`, `project.godot`, `CMakeLists.txt` | Forte |
| 4. Chemins XDG | `~/.cache/<x>`, `~/.config/<x>`, `~/.local/share/<x>`, `~/.var/app/<id>` via table d'alias + `.desktop` + `/usr/bin` | Moyenne |
| 5. Observation | Démon `fanotify` (`FAN_REPORT_DFID_NAME`) enregistrant le processus/paquet créateur dans `/var/lib/hdg-disk/observed.zst` | Observée |

Les marqueurs sont cherchés parmi les noms déjà présents dans l'arbre, sans nouvel accès au disque, et ignorés à l'intérieur d'une source connue : les paquets de `node_modules` ne sont pas des projets.

`analyze_tree` enchaîne détection et attribution, et `IndexPaths::save_scan` enregistre l'ensemble : la CLI et la GUI partagent ces deux fonctions.

L'agrégation par propriétaire additionne uniquement la taille propre de chaque nœud (`node.allocated_bytes - sum(children.allocated_bytes)`), garantissant que la somme des propriétaires + orphelins égale exactement le total du scan sans double comptage.

## Sécurité et nettoyage sûr

Le module `hdg-disk-sources::cleanup` est découpé par responsabilité :

| Fichier | Rôle |
| --- | --- |
| `catalog.rs` | Liste fermée des actions et leurs propriétés (`requires_root`, `takes_path`, sûreté) |
| `plan.rs` | `ActionPlan` : opération typée, construite une fois par demande, affichée par `simulate_action` et lancée par `execute_action` |
| `protect.rs` | Chemins protégés et programmes ouverts |
| `trash.rs` | Corbeille FreeDesktop |
| `audit.rs` | Journal JSONL des exécutions |

- Aucun appel shell libre ni chemin libre dans `hdg-disk-helper` : API D-Bus fermée aux seules 6 actions système (`PaccacheKeep2`, `JournalVacuum`, `CoredumpClean`, `DockerPrune`, `PacmanOrphansRemove`, `SnapperDeleteOld`), authentification Polkit sur `SimulateAction`, `ExecuteAction`, `GetRootSourceStats` et `GetRecentFanotifyEvents`, et accès D-Bus limité à `root` et au groupe `wheel`.
- Garde `is_protected_path` refusant tout chemin relatif ou contenant `.` / `..`, sans jamais canonicaliser le dernier composant (un lien symbolique vers un projet n'expose jamais sa cible). Les zones protégées (`/usr`, `/etc`, `/opt`, `/boot`, `/root`, `/var/lib`, `/.snapshots`, `/timeshift-btrfs`, dossier personnel et ses secrets, `/home` d'autrui, fichiers d'un paquet pacman) sont comparées dans les deux sens : un chemin à l'intérieur d'une zone est refusé, un ancêtre qui la contient aussi. La garde ne s'applique qu'aux actions qui reçoivent un chemin.
- Un seul processus `hdg-disk-helper` configuré par `/etc/hdg-disk/helper.conf` (`HDG_DISK_FANOTIFY=1`), écrivant son état dans `/var/lib/hdg-disk/`. `pacman-db.zst` est public ; `observed.zst` et `actions.log` sont réservés à root (`0600`). `GetObservedCreators` filtre les créateurs selon l'UID donné par le bus : l'appelant voit ses fichiers et ceux de root hors de `/home`. Un auteur non identifié (`UNKNOWN_UID`) n'est montré qu'à root.
- Le helper traite ses travaux longs hors des fils qui servent le bus. Les créateurs observés sont écrits toutes les 60 s et à l'arrêt. Si la surveillance s'interrompt, `FanotifyStatus` la dit inactive.
- L'unité systemd n'active pas `ProtectKernelModules`, qui masquerait `/usr/lib/modules` aux hooks de `pacman -Rns`.
- Secours `pkexec` limité au binaire installé `/usr/lib/hdg-disk/hdg-disk-helper`, jamais à un binaire voisin de l'appelant. Note : le durcissement systemd et les actions privilèges restent à valider sur une VM Arch réelle.
- Vérification préalable qu'aucun processus cible (Firefox, Chromium, VS Code…) ne tourne avant de toucher son cache, reconnu par un nom de répertoire entier.
- Corbeille FreeDesktop par défaut : renommage dans la corbeille personnelle, sinon dans celle du volume (`$top/.Trash/$uid` ou `$top/.Trash-$uid`), sinon copie. Le nom est réservé par création exclusive du `.trashinfo` ; la copie conserve liens symboliques, droits et dates, et refuse fichiers spéciaux et montages imbriqués. Un échec laisse la source intacte.
- Journal d'audit JSONL dans `~/.local/state/hdg-disk/actions.log`, et `/var/lib/hdg-disk/actions.log` pour le helper. Échecs compris. Un journal inaccessible est signalé par `ExecutionResult::audit_warning` sans masquer le résultat.
- Orphelins calculés comme `pacman -Qdtq` : installés comme dépendance et requis par aucun paquet, `optdepends` et `provides` compris.
- Un nom de fichier ou une étiquette de volume peut contenir des séquences d'échappement : la CLI écrit par `out!` et `err!`, qui les neutralisent (`hdg_disk_core::printable`).

## Interface graphique (`hdg-disk-gui`)

| Fichier | Rôle |
| --- | --- |
| `app.rs` | État, scan et cadre de la fenêtre |
| `views/` | Une vue par onglet. Une vue affiche et renvoie les demandes ; `app.rs` les exécute |
| `background.rs` | Travail hors du thread d'interface. Un arrêt inattendu est signalé, jamais attendu sans fin |
| `cleanup_modal.rs` | Simule, confirme et exécute un lot de demandes, et garde affichées celles qui ont échoué |
| `marks.rs` | Éléments marqués, par chemin : un `NodeId` ne vaut que pour un scan |
| `theme.rs`, `widgets.rs`, `icons.rs`, `fonts.rs` | Couleurs, composants, icônes vectorielles et polices |

Règles visuelles :

- Aucun contour, cadre ni séparateur. La hiérarchie vient des espaces et de la taille du texte. Seul l'élément qui a le focus du clavier est cerné.
- Une surface plus claire est réservée aux objets répétés (disques), aux champs et à la modale.
- La couleur porte une information : catégorie, état ou évolution. Le reste est en nuances de gris.
- Une seule action principale par écran. Les actions répétées sur chaque ligne sont de simples textes.
- Une explication s'affiche là où elle sert : dans la ligne dépliée ou au survol.
- Tout tient dans la taille minimale de la fenêtre, 1020 × 640.

Les couleurs viennent de la variante opaque de « Verre noir » (hdg-hyprland). Inter et JetBrains Mono sont chargées depuis `/usr/share/fonts`, avec repli sur les polices d'egui.

Les relevés de l'onglet En direct et les appels au helper se font en arrière-plan, à 1,5 s d'intervalle et seulement quand l'onglet est ouvert. Un refus de Polkit arrête le flux fanotify au lieu de redemander l'autorisation.

## Volumes et santé (`hdg-disk-volumes`)

UDisks2 est retenu plutôt que `mount`, `cryptsetup` et `smartctl` dans le helper : il gère déjà les droits par Polkit et les points de montage, et le helper garde sa liste fermée d'actions.

| Fichier | Rôle |
| --- | --- |
| `model.rs` | État typé du stockage, construit en une fois depuis `GetManagedObjects`. Ni D-Bus ni affichage |
| `client.rs` | Opérations, traduction des erreurs et surveillance |
| `props.rs` | Lecture tolérante des propriétés : une propriété absente vaut « inconnu » |
| `busy.rs` | Programmes qui retiennent un volume, d'après `/proc` |

- `watch` attend les signaux du service et relit l'état 200 ms après le dernier, 1 s au plus après le premier. Il n'y a aucune interrogation périodique.
- `is_critical` protège les volumes du système. L'interface masque l'action, et le client la refuse aussi.
- Le démontage n'est jamais forcé. L'éjection démonte et verrouille chaque volume, puis éteint le disque ; elle s'arrête au premier échec.
- La phrase secrète est gardée dans `Zeroizing`. La GUI efface aussi l'historique d'annulation du champ de saisie. Les copies faites par la bibliothèque D-Bus et par UDisks2 échappent à ce contrôle.
- La santé affichée est la dernière connue d'UDisks2. Une nouvelle lecture peut réveiller le disque : elle n'est faite que sur demande.
- Les tests parlent en D-Bus réel à un faux service (`tests/support`), et `scripts/demo-volumes.sh` le met à disposition de la CLI et de la GUI. L'accord de Polkit et les vrais disques ne sont pas couverts.

## Mesure des gains

`estimated_bytes` et `bytes_freed` valent `None` (« inconnu ») quand aucune mesure n'est fiable. Aucune fraction forfaitaire n'est appliquée.

| Action | Avant exécution | Après exécution |
| --- | --- | --- |
| `paccache_keep2` | Taille des fichiers listés par `paccache -dvv`, sans doublon entre les deux passes | Cache mesuré avant et après |
| `journal_vacuum` | Taille au-delà de 500 Mio | Répertoire mesuré avant et après |
| `coredump_clean` | Fichiers de plus de 7 jours | Répertoire mesuré avant et après |
| `pacman_orphans_remove` | Taille installée | Taille installée |
| `docker_prune`, `podman_prune` | Inconnu | Ligne `Total reclaimed space` |
| `flatpak_unused`, `snapper_delete_old` | Inconnu | Inconnu |
| `cargo_gc`, cache `yay` | Inconnu | Répertoire mesuré avant et après |
| Mise à la corbeille | Taille récupérable au vidage | 0 |

Une mesure dont une partie est illisible est aussi « inconnue ».

## Commandes externes

`hdg-disk-sources::command` exécute les commandes de mesure en locale `C.UTF-8`, lit stdout et stderr pendant l'exécution et distingue outil absent, échec et délai dépassé (5 s, 30 s pour `paccache`). Un échec apparaît dans les notes de la source concernée ; un outil absent est ignoré.

## Historique (`redb`)

- Propriétaires indexés par `(scan, couche, nom)` : deux couches peuvent porter le même nom.
- Les codes de couche (`layer_code`) sont stables et ne doivent jamais être réattribués.
- Rétention par racine, appliquée à chaque enregistrement : les 5 derniers scans, puis un par jour sur une semaine, un par semaine sur huit et un par mois sur un an.
- La base est compactée quand elle dépasse 16 Mio et que plus de la moitié est vide.

## Formats persistants

Chaque fichier `zstd` commence par la version de son propre format (`hdg-disk-index/src/snapshot.rs`). Changer une structure impose d'incrémenter sa version : le fichier ancien est alors ignoré et recalculé.

## Intégration et livraison

| Workflow | Déclencheur | Rôle |
| --- | --- | --- |
| `ci.yml` | PR et fusion, hors documentation seule | Versions, format, Clippy, tests, `io_uring` |
| `audit.yml` | Dépendances modifiées, chaque semaine | `cargo-deny` selon `deny.toml` |
| `package.yml` | Empaquetage modifié, appelé par la release | `scripts/package.sh` : paquet Arch et archive portable |
| `release.yml` | Tag `v*` | Contrôle du tag, paquets, empreintes, attestation, publication |
| `site.yml` | `site/` modifié sur `main` | Publication sur GitHub Pages |

Les actions sont épinglées par SHA et chaque workflow n'a que les droits de lecture, sauf la publication. Seule la branche `main` écrit le cache Cargo.

Le site est statique, sans dépendance ni étape de construction : contenu dans `site/data.js`, comportement dans `site/app.js`. Il est à mettre à jour avec les commandes et l'architecture qu'il décrit.

## Risques et parades

| Risque | Parade implémentée |
| --- | --- |
| Quotas btrfs désactivés | Seuls les vrais snapshots sont comptés (`btrfs subvolume list -s`). Détection d'échec de `btrfs qgroup show`, repli mesuré et note explicite vers `btrfs quota enable` / `btrfs filesystem du` |
| Débordement de file `fanotify` | Gestion explicite de `FAN_Q_OVERFLOW` : incrément du compteur, événement `OVERFLOW_RESCAN_NEEDED` et invitation au rescan |
| Surface d'attaque du helper root | API D-Bus fermée sans chemin libre + vérification Polkit `auth_admin_keep` |
| Heuristique XDG imparfaite | Confiance affichée + éditeur d'alias utilisateur dans `~/.config/hdg-disk/aliases.toml` |
