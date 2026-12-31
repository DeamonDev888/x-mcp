# Consignes du projet

## Règles

- Ne jamais passer par l'API officielle de X : ne pas la proposer ni l'ajouter.
- Garder Obscura (léger, sans tête, Rust) ; ni Chrome ni Edge pour piloter X.
- Obscura tourne toujours en mode stealth (`SERVE_ARGS`, `src/browser/process.rs`) : ne pas le
  rendre facultatif.
- Ne jamais afficher `.env` ni la session.
- Contourner les problèmes techniques (API absentes d'Obscura, interface changée, lenteurs), pas les
  refus de X, les CAPTCHA ni les vérifications de compte : les signaler.

## Essais

- `cargo test`, puis `cargo clippy --all-targets -- -D warnings`.
- Les tests locaux imitent les deux interfaces de X : vérifier aussi en direct.
- En direct : peu d'appels et espacés ; ne modifier que @NASAHubble et remettre son état ensuite.
- Avant un serveur d'essai, vérifier que le port est libre (des tunnels ssh en occupent).

## Publication

Seulement sur demande, en suivant `docs/PUBLICATION.md`. `TODO.md` reste hors de Git.
