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

## Notes techniques

`src/browser/type_char.js` fabrique les événements clavier en JavaScript : la page peut l'observer.

## Compatibilité avec X et contournement des blocages navigateur

Obscura n'offre pas toutes les API d'un navigateur complet. Quand les scripts de X s'appuient sur
une API absente ou bouchonnée, X rejette silencieusement ou renvoie un HTTP 404 :

- `PerformanceNavigationTiming` / `PerformanceResourceTiming` absents (2026-12-30) : l'application X
  s'arrêtait avant d'interroger le serveur et toutes les pages restaient vides.
- `Element.prototype.animate` bouchonné sans mise à jour de `getComputedStyle()` (`color`,
  `transform`) (2026-12-31) : la génération du jeton de transaction côté client de X
  (`x-client-transaction-id`) échouait, provoquant des **HTTP 404** sur `CreateRetweet`,
  `1.1/session/update.json` et `1.1/graphql/viewer_context.json`.

`src/browser/compat.js` complète ces API standards avant l'exécution des scripts de chaque page
(`Page.addScriptToEvaluateOnNewDocument`).

### Démarche quand X bloque un outil

Ne pas supposer qu'un blocage est définitif : la plupart viennent d'un écart entre Obscura et
Chrome que `compat.js` ou la configuration stealth permet de corriger.

1. Appeler `x_scrape_status` et vérifier `diagnostic` : `stealth.build` doit valoir `full`,
   `missing_apis` nomme une API absente d'Obscura, `recent_js_errors` les erreurs des pages.
2. Les mêmes erreurs sont écrites dans le journal au niveau `warn`, sans réglage particulier.
3. Lancer avec `LOG_LEVEL="info,x_mcp=debug"` et examiner `requête POST vers X` / `réponse de X` :
   - Un **HTTP 404** sur une mutation GraphQL (`CreateRetweet`, `CreateTweet`…) ou un résultat vide
     indique en général un problème de génération d'en-tête client (`x-client-transaction-id`, API
     Web Animations, `SubtleCrypto`, SVG, etc.).
   - Tester l'API suspecte directement dans Obscura (`obscura fetch --stealth -q -e "..." data:text/html,...`),
     ajouter le polyfill standard dans `src/browser/compat.js`, le déclarer dans `COMPAT_APIS`
     (`src/browser/diagnostics.rs`) et ajouter un test dans `tests/browser.rs`.
4. Une erreur « interface non reconnue » ou un élément introuvable alors que la page s'affiche : X a
   changé son interface (`src/scraper/web.rs`, `src/scraper/js.rs`).
5. Garder des appels espacés et réalistes ; éviter de surcharger `--user-agent` séparément du
   profil TLS d'Obscura.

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
