<div align="center">

<img src="packaging/arch/hdg-disk.svg" alt="Logo hdg-disk" width="96" />

# hdg-disk

**Gestionnaire de stockage natif pour Arch Linux**  
*Qu'est-ce qui remplit mon disque — et à quel programme cela appartient-il ?*

[![CI](https://img.shields.io/github/actions/workflow/status/hdg-zero/hdg-disk/ci.yml?branch=main&style=flat-square&label=CI&labelColor=000000&color=8297a6)](https://github.com/hdg-zero/hdg-disk/actions/workflows/ci.yml)
[![Version](https://img.shields.io/github/v/release/hdg-zero/hdg-disk?style=flat-square&label=Version&labelColor=000000&color=8297a6)](https://github.com/hdg-zero/hdg-disk/releases)
![Arch Linux](https://img.shields.io/badge/Arch_Linux-x86__64-8297a6?style=flat-square&labelColor=000000&logo=arch-linux&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-2024-8297a6?style=flat-square&labelColor=000000&logo=rust&logoColor=white)
![Licence](https://img.shields.io/badge/Licence-MIT%20%2F%20Apache--2.0-8297a6?style=flat-square&labelColor=000000)

**[Documentation interactive](https://hdg-zero.github.io/hdg-disk/)** · [Télécharger](#-téléchargement--installation) · [Vue d'ensemble](#-pourquoi-hdg-disk-) · [Attribution](#-attribution-en-5-couches) · [CLI](#-utilisation-cli) · [GUI](#-interface-graphique-hdg-disk-gui) · [Volumes](#-volumes--santé-des-disques) · [Sécurité](#-nettoyage-sûr--services)

<img src="docs/images/arborescence.png" alt="Onglet Arborescence : contenu du dossier personnel et treemap synchronisée" width="900" />

</div>

---

## ⚡ Aperçu rapide

Les analyseurs classiques (`ncdu`, `dua`, `gdu`, `baobab`) répondent à *« quel dossier est gros ? »*. **hdg-disk** répond en quelques secondes à *« quel programme ou poste Arch en est propriétaire, qu'est-ce qui a grossi depuis hier, et comment nettoyer sans risque ? »*. Il monte et éjecte aussi les volumes, et surveille la santé des disques.

```text
$ hdg-disk scan /usr --top 5
hdg-disk — /usr (1.76 Gio en 122 ms | 48058 inodes, 6 liens durs dédupliqués, 0 erreurs)
Alloué : 1.76 Gio | Apparent : 1.68 Gio

Alloué       Apparent     Part   Barre                Chemin
1004 Mio     983 Mio       55.7% ██████████░░░░░░░░ /usr/lib
471 Mio      467 Mio       26.2% █████░░░░░░░░░░░░░ /usr/lib/x86_64-linux-gnu
459 Mio      400 Mio       25.4% █████░░░░░░░░░░░░░ /usr/share

$ hdg-disk sources /
Sources Arch détectées : 4 (10.6 Gio au total)

Alloué       Catégorie      Source                             Action
6.32 Gio     Développement  Artefacts Cargo (target/)          cargo clean (par projet)
2.29 Gio     Développement  Autres caches dev (npm, pip…)      Purge ciblée / corbeille XDG
1.99 Gio     Développement  Caches Cargo & Rustup              cargo clean gc / rustup
16.0 Mio     Système        Journal systemd                    journalctl --vacuum-size=500M
```

---

## 📦 Téléchargement & Installation

Chaque version publiée ([Releases](https://github.com/hdg-zero/hdg-disk/releases)) contient un paquet Arch et une archive portable issus de la même compilation, avec empreintes SHA-256 et attestation de provenance : `gh attestation verify <fichier> --repo hdg-zero/hdg-disk`.

### 1. Paquet natif Arch Linux (`.pkg.tar.zst`) — *Recommandé*

Téléchargez `hdg-disk-*-x86_64.pkg.tar.zst` depuis la dernière [Release](https://github.com/hdg-zero/hdg-disk/releases) :

```bash
sudo pacman -U hdg-disk-*-x86_64.pkg.tar.zst
```

Le paquet installe automatiquement :
- `hdg-disk` (`/usr/bin/hdg-disk`) et `hdg-disk-gui` (`/usr/bin/hdg-disk-gui`) + entrée bureau `.desktop`
- `hdg-disk-helper` (`/usr/lib/hdg-disk/hdg-disk-helper`) + conf D-Bus (groupe `wheel`) & politique Polkit (`auth_admin_keep`)
- L'unité systemd unique `hdg-disk-helper.service` et `/etc/hdg-disk/helper.conf` (fanotify désactivé par défaut)
- Le hook libalpm `90-hdg-disk-pacman.hook` qui rafraîchit `/var/lib/hdg-disk/pacman-db.zst` après chaque transaction `pacman`

### 2. Archive portable (`.tar.gz`)

Pour une installation sans `pacman`, sur Arch ou une distribution aux bibliothèques aussi récentes.

Téléchargez `hdg-disk-*-x86_64-linux.tar.gz`, extrayez et lancez le script d'installation inclus :

```bash
tar -xzf hdg-disk-*-x86_64-linux.tar.gz
cd hdg-disk-*

# Installation utilisateur sans root (~/.local/bin) :
./install.sh

# Ou installation système complète (avec helper D-Bus, Polkit, systemd, hook pacman) :
sudo ./install.sh --system
```

### 3. Compiler depuis les sources

```bash
git clone https://github.com/hdg-zero/hdg-disk.git
cd hdg-disk
cargo build --release --locked --workspace
```

---

## 🎯 Pourquoi hdg-disk ?

| Fonctionnalité | Ce que fait hdg-disk |
| :--- | :--- |
| **Scanner parallèle `statx`** | `openat` + `RawDir` (`getdents64`) + `statx` sur `crossbeam-deque` — pas de `PathBuf` par fichier, déduplication des liens durs (`stx_nlink > 1`), repli `jwalk`, option `--features io-uring`. |
| **Pièges Linux gérés** | Respecte `/proc/self/mountinfo` (sous-volumes **btrfs** inclus), distingue **alloué** (`st_blocks × 512`) et **apparent** (images `qcow2`), détecte les **fichiers supprimés encore ouverts** (`/proc/*/fd`). |
| **15+ détecteurs Arch** | `*/target/` Cargo, `~/.cargo`/`~/.rustup`, `/var/cache/pacman/pkg`, builds AUR (`paru`/`yay`), paquets orphelins, `journald`, `coredump` par binaire, navigateurs, Flatpak OSTree, Docker, Podman, snapshots btrfs (`qgroups` exclusifs), VM `qcow2`, corbeille, `npm`/`pip`/`uv`/`sccache`/`blender`/`godot`. |
| **Instantanés & Croissance** | Rechargement instantané en **< 300 ms** au lancement (`postcard` + `zstd`), puis historique transactionnel `redb` pour voir **ce qui a grossi** entre deux scans, avec rétention automatique sur un an. |
| **Nettoyage sûr** | Simulation à blanc par défaut, exécution de la commande exacte affichée, blocage des fichiers système et des paquets pacman, corbeille FreeDesktop par défaut et journal d'audit. |
| **Volumes et santé** | Montage, déverrouillage LUKS, éjection et santé SMART/NVMe par UDisks2, sans privilège supplémentaire ; si un volume est occupé, les programmes qui le retiennent sont nommés. |
| **Surveillance en direct** | Débits `cgroups v2` (`io.stat`), `/proc/<pid>/io` et démon `fanotify` optionnel pour attraper les processus qui écrivent *maintenant*. |

> [!NOTE]
> hdg-disk ne réimplémente pas la recherche de fichiers en double : utilisez **`czkawka-gui`** en complément (proposé en dépendance optionnelle).

---

## 🧠 Attribution en 5 couches

Chaque octet est rattaché à la couche la plus fiable qui le reconnaît, avec un **badge de confiance** affiché dans la CLI et la GUI (sans double comptage : la somme des propriétaires + orphelins égale exactement 100 % du scan) :

| Couche | Mécanisme | Confiance | Couvre |
| :---: | :--- | :---: | :--- |
| **1** | Lecture directe de `/var/lib/pacman/local/*/{desc,files}` | 🟢 **Certaine** | `/usr`, `/etc`, `/opt` |
| **2** | 15+ détecteurs Arch (cargo, pacman, Docker, qgroups, journald…) | 🟢 **Certaine** | `/var`, conteneurs, VM, snapshots |
| **3** | Marqueurs (`CACHEDIR.TAG`, `Cargo.toml`, `package.json`, `.git`…) | 🔵 **Forte** | `target/`, `node_modules`, dépôts |
| **4** | Chemins XDG (`~/.cache`, `~/.config`, `~/.local/share`, `~/.var/app`) | 🟡 **Moyenne** | Données et caches utilisateur |
| **5** | Démon `fanotify` (`FAN_REPORT_DFID_NAME` → PID → exécutable → paquet) | 🟠 **Observée** | Tout fichier écrit depuis l'activation |

---

## 🏛️ Architecture & Sécurité

Seul le binaire restreint `hdg-disk-helper` peut s'exécuter en `root` (à la demande via D-Bus + Polkit `auth_admin_keep`). La GUI `hdg-disk-gui` et le scanner tournent **toujours en utilisateur**.

```mermaid
flowchart LR
    subgraph User["Espace utilisateur (sans root)"]
        CLI["hdg-disk (CLI)"]
        GUI["hdg-disk-gui (egui)"]
        CORE["hdg-disk-core\nstatx • arbre arène • ncdu"]
        SRC["hdg-disk-sources\npacman • 15 détecteurs • cleanup"]
        IDX["hdg-disk-index\nzstd • redb"]
        VOL["hdg-disk-volumes\ndisques • montage • SMART"]
        CLI --> CORE & SRC & IDX & VOL
        GUI --> CORE & SRC & IDX & VOL
    end

    subgraph System["Service du système (root)"]
        UDISKS["UDisks2"]
    end

    subgraph Root["Helper restreint (root)"]
        HELPER["hdg-disk-helper\nAPI D-Bus whitelistée"]
        POLKIT["Polkit\nauth_admin_keep"]
        FAN["fanotify\n(démon optionnel)"]
        HELPER --- POLKIT
        HELPER --- FAN
    end

    VOL -- "D-Bus org.freedesktop.UDisks2" --> UDISKS
    UDISKS --- POLKIT

    CLI -- "D-Bus io.github.hdg_zero.Disk" --> HELPER
    GUI -- "D-Bus io.github.hdg_zero.Disk" --> HELPER
    HELPER -- "Créateurs observés, filtrés par UID" --> CLI & GUI
```

---

## 💻 Utilisation CLI

```bash
# Scanner un dossier ou / (équivalent -x activé par défaut)
hdg-disk scan /
hdg-disk scan / --save                 # Sauvegarde l'instantané zstd + l'historique redb
hdg-disk scan /usr --json-ncdu         # Export JSON interopérable ncdu v1
hdg-disk scan ~ --json --exclude ~/.cache   # Totaux et classement en JSON, sans un dossier

# Tableau de bord des sources Arch détectées
hdg-disk sources /

# Attribution par programme (5 couches)
hdg-disk programs /
hdg-disk programs / --cached           # Lecture instantanée depuis le dernier instantané

# Ce qui a grossi depuis le scan précédent
hdg-disk growth /

# Fichiers supprimés encore tenus ouverts par un processus (lsof +L1)
hdg-disk open-deleted

# Écritures en direct (cgroups v2 + /proc/<pid>/io + fanotify)
hdg-disk live --interval 2 --count 5

# Disques, volumes et santé SMART
hdg-disk volumes
hdg-disk mount PHOTOS                  # Par nom, UUID ou périphérique ; --read-only possible
hdg-disk unlock /dev/sdb2              # Demande la phrase secrète, puis monte le contenu
hdg-disk eject /dev/sdb                # Démonte et verrouille tout, puis éteint le disque
hdg-disk health --refresh

# Nettoyage sûr (toujours en simulation tant que --execute n'est pas passé)
hdg-disk clean --list
hdg-disk clean journal_vacuum
hdg-disk clean journal_vacuum --execute
hdg-disk clean paccache_keep2 --keep 3 # Versions conservées par paquet (2 par défaut)
hdg-disk clean move_to_trash --path ~/.cache/exemple --execute
```

`sources`, `programs`, `growth`, `open-deleted`, `volumes` et `health` acceptent aussi `--json`. Codes de sortie : `0` succès, `1` erreur, nettoyage en échec, disque défaillant ou données absentes (pas d'historique, pas de cache), `2` arguments invalides.

---

## 🖥️ Interface graphique (`hdg-disk-gui`)

```bash
hdg-disk-gui [CHEMIN]
```

<div align="center">
<img src="docs/images/sources.png" alt="Onglet Sources : répartition par catégorie, puis une ligne par source avec sa taille et son nettoyage" width="900" />
</div>

L'interface reprend les couleurs « Verre noir » de [hdg-hyprland](https://github.com/hdg-zero/hdg-hyprland) : fond noir pur, accent bleu-gris. Elle n'a ni cadre ni séparateur : les espaces et la taille du texte suffisent à la structurer. Elle utilise `inter-font` et `ttf-jetbrains-mono-nerd` si ces paquets sont installés, sinon les polices intégrées.

| Onglet | Rôle |
| :--- | :--- |
| **Sources** | Une ligne par source, filtrable par catégorie. Cliquer la déplie : ce qu'elle contient, l'effet d'un nettoyage et ses éléments. *Nettoyer* simule d'abord, puis demande confirmation. |
| **Programmes** | Taille et évolution de chaque propriétaire, filtrables par couche. À droite, ses principaux emplacements, et la correction d'une attribution XDG (`~/.config/hdg-disk/aliases.toml`). |
| **Arborescence** | Dossiers triés par taille allouée et **treemap** synchronisée. Le marquage multiple est conservé d'un scan à l'autre et traité en une seule confirmation. |
| **Croissance** | Comparaison de deux scans, par programme et par dossier, et courbe des principaux propriétaires. |
| **En direct** | Débits par application et par processus (relevés seulement quand l'onglet est ouvert : **0 % CPU au repos**), flux `fanotify` et fichiers fantômes. |
| **Volumes** | Pour chaque disque : santé, occupation, montage, déverrouillage, éjection et analyse d'un volume en un clic. |

---

## 💽 Volumes & santé des disques

<div align="center">
<img src="docs/images/volumes.png" alt="Onglet Volumes, avec trois disques simulés : santé, occupation et actions" width="900" />
</div>

- **Aucun nouveau privilège** : hdg-disk passe par [UDisks2](https://storaged.org/), le service déjà utilisé par les bureaux Linux. C'est lui qui monte, et Polkit qui autorise.
- **Temps réel** : un disque branché ou retiré apparaît sans actualisation, et rien n'est interrogé périodiquement.
- **Système protégé** : ni démontage, ni verrouillage, ni éjection pour ce qui porte `/`, `/boot`, `/home` ou l'échange actif.
- **Volume occupé** : le message nomme les programmes qui le retiennent. Rien n'est démonté de force.
- **Phrase secrète** : jamais acceptée en argument de commande, et effacée de la mémoire de hdg-disk après usage.
- **Santé** : la dernière mesure connue est affichée sans réveiller le disque. « Relire la santé » ou `--refresh` en demande une nouvelle.

Partitionnement et formatage ne sont pas proposés.

---

## 🛡️ Nettoyage sûr & Services

- **Protection stricte** : refus de `/`, `/usr`, `/etc`, `/opt`, `/boot`, `/root`, `/var/lib`, des snapshots btrfs, du dossier personnel entier, de ses secrets (`~/.ssh`, `~/.gnupg`, `~/.password-store`, trousseaux), de tout fichier d'un paquet pacman, et de tout répertoire qui contient l'un d'eux.
- **Simulation fidèle** : la commande affichée est celle qui est exécutée. Une suite de commandes s'arrête au premier échec, et l'espace libéré est mesuré avant et après, ou lu dans la sortie de l'outil (Docker, Podman). Sans mesure fiable, hdg-disk affiche « inconnu » plutôt qu'une estimation.
- **Vérification des processus actifs** : bloque le nettoyage d'un cache navigateur/IDE tant que le programme tourne.
- **Réversible par défaut** : les suppressions utilisateur passent par la corbeille FreeDesktop, celle du dossier personnel (`~/.local/share/Trash`) ou celle du volume (`.Trash-$UID`). L'espace n'est récupéré qu'au vidage. `trash_empty` ne vide que la corbeille personnelle.
- **Paquets orphelins** : même définition que `pacman -Qdtq` ; une dépendance optionnelle d'un paquet installé n'est pas orpheline.
- **Snapshots snapper** : `snapper cleanup number` applique la rétention `NUMBER_LIMIT` de chaque configuration.
- **Affichage sûr** : la CLI neutralise les séquences d'échappement que peut contenir un nom de fichier ou une étiquette de volume.
- **Journal d'audit** : chaque exécution, réussie ou non, est tracée dans `~/.local/state/hdg-disk/actions.log`, et dans `/var/lib/hdg-disk/actions.log` pour les actions du helper. Si le journal ne peut pas être écrit, le résultat est affiché avec un avertissement.
- **Confidentialité** : les créateurs observés par `fanotify` (`/var/lib/hdg-disk/observed.zst`) ne sont lisibles que par root ; le helper ne transmet à chacun que ses fichiers et ceux du système.

Activer les services optionnels (sur Arch après installation du paquet) :

```bash
# Helper D-Bus pour le nettoyage système et la lecture des zones root
sudo systemctl enable --now hdg-disk-helper.service

# Optionnel : activer aussi fanotify dans le même helper
sudo sed -i 's/^HDG_DISK_FANOTIFY=.*/HDG_DISK_FANOTIFY=1/' /etc/hdg-disk/helper.conf
sudo systemctl restart hdg-disk-helper.service
```

---

<details>
<summary><b>📂 Structure du workspace, banc de performance & documentation technique</b></summary>

- `crates/hdg-disk-core` : moteur `statx`/`getdents64`, arbre arène, `mountinfo`, diff, `ncdu`, `/proc/*/fd`.
- `crates/hdg-disk-sources` : base pacman, 15 détecteurs, marqueurs, XDG, attribution 5 couches, `cgroups v2`, `cleanup`.
- `crates/hdg-disk-index` : instantanés `zstd` + historique `redb`.
- `crates/hdg-disk-volumes` : client UDisks2 (disques, montage, LUKS, éjection, santé).
- `crates/hdg-disk-helper` : service D-Bus `zbus`, Polkit et démon `fanotify`.
- `crates/hdg-disk-cli` : binaire CLI `hdg-disk`.
- `crates/hdg-disk-gui` : binaire GUI `hdg-disk-gui`.
- `packaging/arch/` : `PKGBUILD`, hook libalpm, unités systemd, D-Bus, Polkit, `.desktop`.
- `scripts/bench.sh` : compare `./scripts/bench.sh /usr` avec `du -xs --block-size=1` (écart vérifié : `0.000 %`) et lance `hyperfine` vs `dua` / `gdu`.
- `scripts/package.sh` : construit le paquet Arch et l'archive portable, comme la release.
- `scripts/demo-volumes.sh` : lance une commande avec des disques simulés, par exemple `scripts/demo-volumes.sh cargo run -p hdg-disk-gui`.
- `site/` : documentation interactive publiée sur GitHub Pages.
- [CHANGELOG.md](CHANGELOG.md) : historique des versions.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) : spécifications internes détaillées, risques et parades.

</details>

---

## 📄 Licence

Ce projet est distribué sous double licence, au choix :

- Licence **MIT** ([LICENSE-MIT](LICENSE-MIT))
- Licence **Apache 2.0** ([LICENSE-APACHE](LICENSE-APACHE))
