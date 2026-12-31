# Mode stealth d'Obscura

État vérifié le 2026-12-30.

## État réel

x-mcp lance toujours `obscura serve --stealth` (`SERVE_ARGS`, `src/browser/process.rs`). Aucun
réglage de x-mcp ne le retire.

Obscura est une dépendance : s'il manque, x-mcp télécharge la version officielle v0.3.0
`no-render-stealth`, vérifie sa somme SHA-256 et l'installe dans `vendor/obscura-v0.3.0-stealth/`
(`src/browser/download.rs`). Cette version est compilée avec la fonctionnalité `stealth`, vérifié
sous Windows : `Stealth mode enabled (TLS fingerprint impersonation + tracker blocking)`.

Un binaire choisi avec `OBSCURA_PATH` peut ne pas l'avoir : `--stealth` n'y fait alors que bloquer
une partie des traqueurs.

| | Sans la fonctionnalité | Avec (version téléchargée) |
|---|---|---|
| Traqueurs bloqués (environ 3500 domaines) | Partiellement | Oui, `fetch()`/XHR compris |
| Transport HTTP et TLS | `reqwest` / `rustls` | `wreq` / BoringSSL, imitant Chrome 145 |
| User-Agent | Chrome 143, Windows | Chrome 145, Windows |
| `navigator` et en-têtes clients alignés sur le transport | Non | Oui |

La liste de blocage ne contient aucun domaine de `x.com` ni de `twimg.com` utile aux pages.

## Vérifier un binaire

```powershell
.\vendor\obscura\obscura.exe --version
.\vendor\obscura\obscura.exe -v serve --stealth --port 0    # Ctrl+C ensuite
```

La ligne à lire (invisible sans `-v`) :

- `Stealth mode enabled (tracker blocking)` : sans la fonctionnalité ;
- `Stealth mode enabled (TLS fingerprint impersonation + tracker blocking)` : avec.

`--help` est identique dans les deux cas et ne prouve rien.

## La version avec la fonctionnalité

Changer de version d'Obscura : modifier `VERSION`, `DIR` et les sommes de contrôle dans
`src/browser/download.rs`, d'après le `SHA256SUMS` de la release.

À prévoir avec cette version :

- `OBSCURA_PROXY` en SOCKS5 n'est pas pris en charge (HTTP seulement) ;
- les racines TLS sont celles embarquées : un antivirus ou un proxy qui intercepte le TLS fera
  échouer les connexions ;
- `OBSCURA_BLOCK_TRACKERS=0` dans l'environnement couperait le blocage.

## Options officielles

| Option | Avis pour x-mcp |
|---|---|
| `--stealth` | Obligatoire, déjà passé. |
| `--platform windows` | Valeur par défaut, cohérente avec le poste. Ne rien passer. |
| `--user-agent` | Ne pas utiliser : il ne change pas le profil TLS, donc crée une incohérence. |
| `--identity` | Ne pas utiliser : il apporte un dossier de stockage (cookies en clair) et un profil qui doubleraient la session chiffrée de x-mcp. |
| `--storage-dir` | Ne pas utiliser, même raison. |
| `--proxy` | Passé par `OBSCURA_PROXY` pour ne pas exposer le mot de passe. |
| `OBSCURA_PROFILE`, `OBSCURA_ROTATE_PROFILE` | À ne pas laisser hériter : une identité qui change sur un même compte est incohérente. |
| `OBSCURA_FINGERPRINT_SEED` | Utile : garde les mêmes valeurs (écran, processeur, mémoire) d'un redémarrage à l'autre. |

Sans graine, la largeur d'écran annoncée change à chaque processus (observé : 1280, 1366, 1536,
3840), et x-mcp relance Obscura après 5 minutes sans usage. La graine est documentée ; son effet n'a
pas été essayé ici.

Fuseau horaire : sur ce poste, Obscura annonce le fuseau de Windows. La valeur par défaut
`Europe/Berlin` des sources ne s'applique pas, et `OBSCURA_TIMEZONE` est resté sans effet.

## Ce que fait x-mcp par-dessus

- Cookies : `Storage.setCookies` dans un contexte par page. La version `stealth` utilise le même
  magasin de cookies, rien à changer.
- User-Agent : x-mcp ne le force pas. Garder ainsi.
- `src/browser/type_char.js` : événements clavier fabriqués en JavaScript et propriété
  `isContentEditable` ajoutée à l'élément. Nécessaires à la saisie, mais observables par la page ;
  `--stealth` ne les couvre pas.

## Constat du 2026-12-30 au soir

1. **Résolu** : les scripts de X lisaient `PerformanceNavigationTiming`, absent d'Obscura, et
   l'application s'arrêtait avant d'interroger X. `src/browser/compat.js` l'ajoute ; le fil
   d'accueil et les profils se lisent de nouveau.
2. **Ouvert** : X sert à ce compte une interface différente. Sur un profil, les publications
   (`article`) s'affichent, mais les `data-testid` dont dépendent la fiche, le menu et les boutons
   ont disparu, et `UserByScreenName` n'est plus demandé. La fiche du compte et les actions sur un
   profil ne fonctionnent donc plus.

Pour voir les codes HTTP des réponses de X : `LOG_LEVEL="info,x_mcp=debug"`.

## Diagnostic initial (avant le correctif)

Symptômes : `X n'a renvoyé aucune donnée (UserByScreenName)`, `ni tweet ni message reconnu après
30 s`, et dans les journaux `Dynamic script fetch error: PerformanceNavigationTiming is not defined`.

### Prouvé

- `PerformanceNavigationTiming` (et `PerformanceResourceTiming`) n'existe pas dans le binaire de développement essayé, ni
  dans les sources v0.3.0. `performance.getEntriesByType("navigation")` renvoie une liste vide.
- Un script de type module qui lit cette classe produit exactement ce message, **avec ou sans
  `--stealth`** (reproduit en local).
- Les messages d'Obscura ne sont écrits qu'au niveau `debug`. Ils n'apparaissent dans les journaux
  qu'à partir du moment où ce niveau a été activé : leur absence avant ne prouve pas que l'erreur
  n'existait pas.
- Avec ce binaire de développement, `--stealth` ne modifiait que le blocage de traqueurs.
- Des refus de X en écriture (`Sorry, that page does not exist`) figurent au journal avant la panne
  des lectures, qui ont alors continué à fonctionner.

### Hypothèses, non prouvées

- **Limite de débit ou refus de X**, la plus plausible : beaucoup d'essais rapprochés, et la panne
  touche toutes les lectures. x-mcp ne relève pas le code HTTP : une réponse 429 en texte simple
  donnerait le même message « aucune donnée ».
- **API manquante** : l'erreur JavaScript peut gêner l'affichage, mais on ne sait pas quel script la
  lève ni si elle existait pendant les lectures réussies.
- **Blocage des traqueurs** : peu probable, aucun domaine utile de X n'est dans la liste.

La PR [#519](https://github.com/h4ckf0r0day/obscura/pull/519), ouverte, ajoute une entrée de
navigation mais pas la classe `PerformanceNavigationTiming`. Aucun ticket sur cette erreur précise
n'a été trouvé.

### Pour trancher

1. Arrêter les appels à X et attendre (le serveur prévoit 15 minutes après une limite de débit), puis
   faire **une seule** lecture avec `LOG_LEVEL=debug`.
2. Relever le code HTTP de la réponse GraphQL (à ajouter dans x-mcp).
3. Si la lecture réussit alors que le message `PerformanceNavigationTiming` est toujours là, l'erreur
   n'est pas la cause.

Ne pas recopier les journaux `debug` ailleurs sans les relire : ils viennent d'une session connectée.

## Limites

D'après la documentation d'Obscura, `--stealth` ne traite ni les CAPTCHA, ni les vérifications
interactives, ni les limites de débit par adresse, ni l'empreinte TCP/IP du système. Il ne garantit
pas que X accepte une action. Un refus ou une vérification de compte se respecte : on ne cherche pas
à le contourner.

Référence : `docs/Configure-stealth-and-proxies.md` dans le dépôt
[Obscura](https://github.com/h4ckf0r0day/obscura).
