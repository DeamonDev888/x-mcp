# Mode stealth

## La règle

x-mcp lance toujours `obscura serve --stealth`. C'est le comportement par défaut et il est
obligatoire : aucune variable, option ou configuration de x-mcp ne le retire. La règle tient en un
endroit, `SERVE_ARGS` dans `src/browser/process.rs`, gardé par le test `obscura_is_always_stealthy`.

## Ce qu'il fait

Avec la version d'Obscura que x-mcp télécharge (v0.3.0 `no-render-stealth`, compilée avec la
fonctionnalité `stealth`) :

- transport HTTP et TLS imitant Chrome 145 ;
- User-Agent, en-têtes et `navigator` alignés sur ce transport ;
- blocage d'environ 3500 domaines de traqueurs.

Un binaire compilé sans la fonctionnalité `stealth` (possible avec `OBSCURA_PATH`) accepte l'option
mais ne fait que bloquer une partie des traqueurs.

## Vérifier un binaire

```powershell
.\vendor\obscura-v0.3.0-stealth\obscura.exe -v serve --stealth --port 0    # Ctrl+C ensuite
```

La ligne attendue est `Stealth mode enabled (TLS fingerprint impersonation + tracker blocking)`.
Sans la fonctionnalité, elle s'arrête à `(tracker blocking)`. `--help` ne permet pas de les distinguer.

## Options

| Option | Choix de x-mcp |
|---|---|
| `--stealth` | Toujours passée |
| `--platform` | Laissée à sa valeur par défaut (`windows`) |
| `--user-agent` | Non : il ne change pas le profil TLS et crée une incohérence |
| `--identity`, `--storage-dir` | Non : les cookies seraient écrits en clair sur le disque |
| Proxy | Par `OBSCURA_PROXY`, pour ne pas exposer le mot de passe ; SOCKS5 non pris en charge |

## Limites

Le stealth ne garantit pas que X accepte une action : des refus ont été observés avec ce mode actif.
Il ne traite ni les CAPTCHA, ni les vérifications de compte, ni les limites de débit.

`src/browser/type_char.js` fabrique les événements clavier en JavaScript : la page peut l'observer.

## Compatibilité avec X

Obscura n'offre pas toutes les API d'un navigateur. Quand les scripts de X en lisent une qui manque
(`PerformanceNavigationTiming` le 2026-12-30), l'application s'arrête et toutes les lectures sont
vides. `src/browser/compat.js` ajoute ce qui manque.

## Diagnostiquer des lectures vides

1. Appeler `x_scrape_status` et lire `diagnostic` : `missing_apis` nomme une API absente d'Obscura,
   `recent_js_errors` les erreurs des pages, `stealth.build` doit valoir `full`.
2. Les mêmes erreurs sont dans le journal au niveau `warn`, sans réglage particulier.
3. Avec `LOG_LEVEL="info,x_mcp=debug"`, chercher `réponse de X` : codes HTTP reçus pendant une
   capture.
4. Une erreur « interface non reconnue » ou un élément introuvable alors que la page s'affiche : X a
   changé son interface.

`obscura=debug` affiche la sortie brute d'Obscura, non masquée. Elle vient d'une session connectée :
la relire avant de la partager.

## Deux interfaces de X

La nouvelle n'a plus de `data-testid` : les boutons sont retrouvés par leur nom accessible ou leur
texte, et les fiches, listes et abonnés sont lus dans les données livrées avec la page
(`src/scraper/web.rs`). Avec Obscura, `innerText` n'y coupe pas les lignes : les messages de X
(page vide, compte introuvable…) sont aussi lus élément par élément (`src/scraper/js.rs`).

## Changer de version d'Obscura

Modifier `VERSION`, `DIR` et les sommes de contrôle dans `src/browser/download.rs`, d'après le
`SHA256SUMS` de la release, puis lancer `cargo test` et une lecture en direct.
