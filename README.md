# Shadow

Un navigateur web minimaliste et fonctionnel écrit en **Rust**, avec une interface originale en **dock flottant** (thème clair/sombre automatique).

Shadow s'appuie sur [wry](https://github.com/tauri-apps/wry) (WebView2 sous Windows, WebKitGTK sous Linux, WKWebView sous macOS) pour le moteur de rendu, et sur [tao](https://github.com/tauri-apps/tao) pour la fenêtre native. Toute la logique du navigateur (onglets, navigation, favoris, historique, raccourcis, zoom) est écrite en Rust.

## Disposition : le Dock flottant

La page web occupe tout l'écran. Tous les contrôles sont regroupés dans un **dock de verre flottant en bas de la fenêtre** :

- **Onglets** : chips alignées à gauche du dock (monogramme coloré du site, titre, bouton fermer)
- **Nouvel onglet** : bouton `+` juste après les onglets
- **Navigation** : précédent, suivant, recharger, accueil au centre-gauche
- **URL / recherche** : grande barre d'adresse au centre du dock, avec icône de sécurité et étoile de favori
- **Menu** : bouton `⋮` à droite du dock
- **Favoris** : une étagère flottante apparaît juste au-dessus du dock dès qu'un favori existe
- **Menu Démarrer** : le bouton `⋮` ouvre un panneau flottant centré au-dessus du dock, façon menu Démarrer de Windows 11 (recherche, onglets ouverts, favoris, récents, actions rapides)
- **Historique, favoris et extensions** : s'ouvrent en surimpression au-dessus de la page, le dock restant visible et cliquable

```
┌──────────────────────────────────────────────────────┐
│                                                      │
│                  page web (plein)                    │
│                                                      │
│         ╭──────── étagère à favoris ────────╮        │
│   ╭─────────────────────────────────────────────────╮│
│   │ ●G  ●Y  ●W  ＋ │ ← → ⟳ ⌂ │ 🔒 url…  ★ │ 100% ⋮ ││
│   ╰─────────────────────────────────────────────────╯│
└──────────────────────────────────────────────────────┘
```

## Lancer

```powershell
cargo run --release
```

Prérequis :

- Rust stable récent
- Windows : le runtime **Microsoft Edge WebView2** (déjà présent sur Windows 10/11 récent)

## Fonctionnalités

- **Onglets** : nouvel onglet (page d'accueil intégrée), fermeture, changement d'onglet, clic molette pour fermer
- **Navigation** : précédent / suivant / recharger / accueil, barre d'adresse intelligente
  - URL complète (`https://…`, `http://…`, `file://…`)
  - domaine seul (`github.com` → `https://github.com`)
  - `localhost:3000` → `http://localhost:3000`
  - sinon : recherche DuckDuckGo
  - les schémas dangereux (`javascript:`, `data:`…) sont refusés
- **Favoris** : étoile dans la barre d'adresse, étagère flottante au-dessus du dock, panneau de gestion, persistés en JSON
- **Historique** : enregistré automatiquement, consultable et effaçable depuis le menu, persisté en JSON
- **Menu Démarrer** : bouton `⋮` → panneau centré façon Windows 11 avec :
  - une barre de recherche (filtre les onglets, favoris et l'historique ; `Entrée` lance la recherche web)
  - les onglets ouverts (activation, fermeture, clic molette pour fermer, nouvel onglet)
  - les favoris épinglés et les pages récentes (accès direct, boutons vers les panneaux complets)
  - une barre d'actions rapides : nouvel onglet, historique, favoris, extensions, recharger, imprimer, outils de développement, zoom
  - `Échap` ou clic à l'extérieur pour fermer
- **Zoom** par onglet (25 % à 300 %)
- **Comptes multiples (`target="_blank"` / `window.open`)** : ouverture dans un nouvel onglet
- **Applications monopages** : l'URL de la barre d'adresse suit les changements `pushState` / `replaceState` / hash
- **Raccourcis clavier** :

| Raccourci | Action |
| --- | --- |
| `Ctrl+T` | Nouvel onglet |
| `Ctrl+W` | Fermer l'onglet |
| `Ctrl+L` | Barre d'adresse |
| `Ctrl+R` / `F5` | Recharger |
| `Ctrl+D` | Ajouter / retirer des favoris |
| `Ctrl+H` | Historique |
| `Ctrl+P` | Imprimer |
| `Ctrl+Tab` / `Ctrl+Maj+Tab` | Onglet suivant / précédent |
| `Ctrl+1` … `Ctrl+8`, `Ctrl+9` | Onglet n, dernier onglet |
| `Alt+←` / `Alt+→` | Précédent / suivant |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom + / − / 100 % |
| `F12` / `Ctrl+Maj+I` | Outils de développement |

## Extensions

Shadow charge les **extensions non empaquetées** (dossiers décompressés contenant `manifest.json`) via WebView2. Le Chrome Web Store ne s'installe pas directement dans Shadow, mais les extensions **déjà installées dans Chrome** peuvent être importées :

1. Dans Shadow : menu `⋮` → **Extensions**.
2. La section **Détectées dans Chrome** liste les extensions utilisateur trouvées dans vos profils Chrome (`Default`, `Profile *`) ; les composants intégrés de Chrome sont ignorés.
3. Cliquez sur **Importer** en face de l'extension voulue : elle est copiée dans `%APPDATA%\Shadow\extensions\`, puis **redémarrez Shadow**.
4. Elle apparaît dans **Chargées dans Shadow** et est active dans les pages.

Le bouton **Rafraîchir** relance la détection, par exemple après avoir installé une nouvelle extension dans Chrome.

Pour une extension absente de Chrome :

1. Récupérer l'extension dans un dossier **décompressé** (archive `.zip` de la page officielle / GitHub, ou `.crx` ouvert avec 7-Zip ou un extracteur de CRX).
2. Dans Shadow : **Extensions** → **Ouvrir le dossier** (`%APPDATA%\Shadow\extensions\`).
3. Y déposer le dossier de l'extension (pas le `.zip`), puis **redémarrer Shadow**.

> Limites WebView2 : seules les extensions non empaquetées sont prises en charge, certaines API Chrome/Edge ne le sont pas, et une extension ajoutée ou importée n'est active qu'après redémarrage de Shadow. Ne mettez que des dossiers d'extension valides dans `extensions\`. L'import copie les fichiers de l'extension mais pas ses données propres (session, réglages) ; pour mettre à jour une extension importée, relancez l'import puis redémarrez Shadow.

## Données enregistrées

- `%APPDATA%\Shadow\bookmarks.json` : favoris
- `%APPDATA%\Shadow\history.json` : historique
- `%APPDATA%\Shadow\extensions\` : extensions non empaquetées chargées au démarrage (déposées ou importées depuis Chrome)
- `%LOCALAPPDATA%\Shadow\webview2\` : profil WebView2 (cookies, cache, stockage des sites, extensions)

## Structure du projet

```
Cargo.toml
src/
  main.rs          # logique du navigateur : fenêtre, onglets, IPC, navigation, stockage
ui/
  chrome.html      # interface : dock flottant (onglets, adresse, navigation), étagère à favoris, surimpressions
  start.html       # page « Nouvel onglet »
  shortcuts.js     # injecté dans les pages : raccourcis clavier + suivi des URL SPA
```

## Limites connues (version 0.1)

- Pas de recherche dans la page (`Ctrl+F`), pas de téléchargements suivis dans l'interface, pas de gestionnaire de mots de passe ni d'extensions depuis le Chrome Web Store.
- Le moteur de rendu est celui du système (WebView2), pas un moteur maison.
- Toujours en un seul processus / une seule fenêtre.
