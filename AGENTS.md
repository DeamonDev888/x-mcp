# Consignes du projet

## Règles

- Ne jamais passer par l'API officielle de X : ne pas la proposer ni l'ajouter.
- Garder Obscura (léger, sans tête, Rust) ; ni Chrome ni Edge pour piloter X.
- Obscura tourne toujours en mode stealth (`SERVE_ARGS`, `src/browser/process.rs`) : ne pas le
  rendre facultatif.
- Ne jamais afficher `.env` ni la session.
- Régler activement les problèmes techniques et protections côté navigateur (API absentes ou
  bouchonnées d'Obscura dans `src/browser/compat.js`, empreinte TLS/stealth, interface changée,
  lenteurs) avant de conclure à un refus de X : inspecter les réponses HTTP/GraphQL
  (`LOG_LEVEL="info,x_mcp=debug"`) et compléter les API Web manquantes, puis signaler clairement
  toute erreur renvoyée par X.

## Essais

- `cargo test`, puis `cargo clippy --all-targets -- -D warnings`.
- Les tests locaux imitent les deux interfaces de X : vérifier aussi en direct.
- En direct : peu d'appels et espacés ; ne modifier que @NASAHubble et remettre son état ensuite.
- Avant un serveur d'essai, vérifier que le port est libre (des tunnels ssh en occupent).

## Publication

Seulement sur demande, en suivant `docs/PUBLICATION.md`. `TODO.md` reste hors de Git.
