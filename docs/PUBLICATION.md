# Procédure de publication

Une version sort à trois endroits : GitHub (binaires), crates.io (`litemcp-x`) et la machine qui fait
tourner le serveur. Une version publiée sur crates.io ne peut pas être remplacée, seulement retirée.

## 1. Vérifier

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`cargo test` complet demande Obscura dans `vendor/obscura-v0.3.0-stealth/` (lancer le serveur une
fois puis `x_browser_control start` le télécharge) ; la CI ne lance pas les tests du
navigateur, ils ne passent donc que sur votre machine.

Les tests locaux imitent X : compiler (`cargo build --release`), puis essayer aussi en direct, au
moins une lecture (`get_x_account_info`) et `x_scrape_status` (`diagnostic`). Si X ne renvoie rien, ne
pas publier.

En direct : peu d'appels et espacés, sur un port libre (des tunnels ssh en occupent). N'agir que sur
le compte d'essai @NASAHubble, remettre son état ensuite et relire sa fiche pour le confirmer.

## 2. Numéro de version

Changer `version` dans `Cargo.toml`, puis `cargo build` pour mettre à jour `Cargo.lock`.
Correctif : `x.y.Z` ; nouveaux outils ou changement de comportement : `x.Y.0`.
Mettre à jour `README.md` (dont le tableau « État ») si les outils ou le comportement changent.

## 3. Contrôler ce qui part

```
git status
cargo package --list --allow-dirty
```

Ni `.env`, ni `session.dat`, ni `logs/`, ni `failures/`, ni `TODO.md` ne doivent apparaître dans le
paquet.

## 4. Commiter, pousser, taguer

```
git add -u
git add <les nouveaux fichiers, un par un>
git commit -m "feat: release vX.Y.Z — ..."
git push origin main
git tag -a vX.Y.Z -m vX.Y.Z
git push origin vX.Y.Z
```

Le tag déclenche `.github/workflows/release.yml` (contrôles, puis binaires Windows, Linux et macOS).

```
gh run watch
gh release view vX.Y.Z
```

Le build macOS échoue parfois faute de machine : `gh run rerun <id> --failed`.

## 5. crates.io

Après la réussite de la release :

```
cargo publish --dry-run
cargo publish
```

## 6. Déployer

Arrêter le serveur en service, puis :

```
cargo build --release
bin\launch.bat
```

Sur une autre machine : `cargo install litemcp-x`, ou le binaire de la release (vérifier avec
`SHA256SUMS.txt`). Contrôler ensuite `x_auth_status`.

## Revenir en arrière

- crates.io : `cargo yank --version X.Y.Z litemcp-x`, puis publier un correctif.
- GitHub : `gh release delete vX.Y.Z`, et ne pas réutiliser le même numéro.
- Machine : `git checkout vA.B.C` puis `cargo build --release`.
