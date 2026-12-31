# x-mcp

Serveur MCP pour X (Twitter), écrit en Rust. Il lit des tweets, gère des listes et publie, à travers
le navigateur sans interface [Obscura](https://github.com/h4ckf0r0day/obscura). Le protocole MCP est
servi par la bibliothèque `litemcp`.

> Automatiser X peut enfreindre ses conditions d'utilisation et mener à une restriction du compte.
> Obscura est toujours lancé avec `--stealth`, par défaut et sans réglage pour le retirer. Son effet
> dépend de la façon dont Obscura est compilé : voir [docs/STEALTH.md](docs/STEALTH.md).
> Les publications sont réelles et immédiates.

## Décision : pas d'API officielle

Ce projet ne passe jamais par l'API officielle de X. Ne pas la proposer ni l'ajouter.

## Démarrer

Il faut :

- Rust 1.89 ou plus récent (`litemcp` 0.13.0 est résolu automatiquement depuis crates.io) ;
- ou installez directement avec `cargo install litemcp-x`, ou téléchargez le binaire Windows / Linux / macOS depuis les *Releases* GitHub ;
- Obscura : rien à installer. C'est une dépendance que le serveur télécharge lui-même au premier
  besoin (voir plus bas) ;
- Chrome ou Edge, seulement pour la fenêtre de connexion ;
- PostgreSQL avec pgvector, facultatif, pour enregistrer les tweets.

```
copy .env.example .env
bin\launch.bat
```

Le script compile le programme s'il n'existe pas encore, puis sert sur `http://localhost:3142/mcp` (`--port` ou `FASTMCP_PORT` pour en changer).
Après une modification du code, recompilez avec `cargo build --release`.

## Se connecter à X

```
bin\launch.bat login
```

Une fenêtre s'ouvre : connectez-vous vous-même, elle se ferme ensuite. Vous pouvez aussi demander à
l'assistant « connecte-moi à X » ; il appelle alors `x_auth_login`. Le programme ne voit jamais le mot
de passe. La session est chiffrée dans `session.dat`. N'envoyez jamais vos cookies ni votre mot de
passe dans une conversation.

| Commande | Effet |
|---|---|
| `x-mcp login` | Se connecter et attendre le résultat |
| `x-mcp status` | État de la configuration et dernier état connu de la session |
| `x-mcp status --verify` | Idem, en vérifiant la session auprès de X |
| `x-mcp logout` | Supprimer la session de cette machine (pas des autres appareils) |
| `x-mcp import-cookies` | Sans fenêtre possible : saisir `auth_token` et `ct0`, copiés de votre navigateur |

Ces deux cookies valent un mot de passe : ne les partagez pas et ne les ajoutez jamais à Git. Les
variables `X_AUTH_TOKEN` et `X_CT0` restent acceptées, mais ne servent qu'en l'absence de
`session.dat`.

### Si la session tombe

1. L'outil en cours échoue avec `"status": "auth_required"` et la marche à suivre. Rien n'a été publié.
2. La fenêtre de connexion s'ouvre d'elle-même, une seule fois (`X_AUTO_LOGIN=false` pour l'éviter).
3. Une fois connecté, relancez la demande. Il est inutile de redémarrer le serveur, même après un
   `x-mcp login` lancé dans un autre terminal.

En attendant, `scrape_x_profile` continue sans session, avec les tweets que X montre à un visiteur.

| État (`auth_state`) | Cause | Que faire |
|---|---|---|
| `not_configured` | Aucune session enregistrée | `x-mcp login` |
| `unverified` | Session enregistrée, pas encore utilisée | Rien, ou `x-mcp status --verify` |
| `active` | Tout va bien | Rien |
| `expired` | X a déconnecté la session | `x-mcp login` |
| `locked` | X demande une vérification du compte | `x-mcp login`, puis terminer la vérification dans la fenêtre |
| `suspended` | Compte suspendu | Contacter le support de X |
| `rate_limited` | Trop de requêtes | Attendre, puis espacer les appels |

## Client MCP

```json
{ "mcpServers": { "x": { "type": "http", "url": "http://localhost:3142/mcp" } } }
```

Avec Claude Code : `claude mcp add --transport http x http://localhost:3142/mcp`

Le serveur n'écoute que sur la machine locale. Pour l'ouvrir au réseau (`FASTMCP_HOST`), il faut définir
`MCP_BEARER_TOKEN` (24 caractères au moins), que le client envoie dans l'en-tête
`Authorization: Bearer …`. La liaison n'est pas chiffrée : passez par un tunnel ou un proxy TLS.

Le serveur se signale à MCP Control ; `--no-announce` l'en empêche. Les autres réglages sont décrits
dans `.env.example`.

## Outils

| Outil | Paramètres (`?` = facultatif) |
|---|---|
| `x_auth_status` | `verify?` (false) |
| `x_auth_login`, `x_auth_logout` | |
| `x_scrape_status` | |
| `x_browser_control` | `action` : `start`, `stop` ou `restart` |
| `scrape_x_search` | `query`, `limit?` (10), `save_to_db?` (false) |
| `scrape_x_profile` | `username`, `limit?`, `save_to_db?` |
| `scrape_x_list` | `list_id`, `limit?`, `save_to_db?` |
| `scrape_x_tweet` | `tweet_id`, `limit?` (10), `save_to_db?` (false) — lit le tweet, son fil parent (`ancestors`) et ses commentaires (`replies`), et permet de descendre dans les réponses imbriquées |
| `scrape_x_home` | `limit?` (10), `save_to_db?` (false) — fil d'accueil `/home` |
| `scrape_x_notifications` | `limit?` (10), `mentions_only?` (true), `save_to_db?` (false) |
| `list_user_lists` | |
| `create_x_list` | `name`, `description?`, `private?` (false) |
| `delete_x_list` | `list_id` |
| `add_user_to_x_list` | `username`, `list_identifier` |
| `bulk_add_users_to_x_list` | `usernames` (20 au maximum), `list_identifier` |
| `list_x_list_members` | `list_id`, `limit?` (20) |
| `remove_user_from_x_list` | `username`, `list_identifier` |
| `update_x_list` | `list_id`, `name?`, `description?`, `private?` |
| `get_x_account_info` | `username?` (le compte connecté) |
| `list_x_following`, `list_x_followers` | `username?`, `limit?` (20) |
| `update_x_profile` | `name?`, `bio?`, `location?`, `website?` |
| `mute_x_user`, `unmute_x_user` | `username` |
| `block_x_user`, `unblock_x_user` | `username` |
| `post_x_tweet` | `content`, `media_path?` |
| `reply_to_x_tweet`, `quote_x_tweet` | `tweet_id`, `content` |
| `delete_x_tweet` | `tweet_id` |
| `like_x_tweet`, `unlike_x_tweet` | `tweet_id` |
| `retweet_x_tweet`, `unretweet_x_tweet` | `tweet_id` |
| `follow_x_user`, `unfollow_x_user` | `username` |

Si Obscura manque, le serveur télécharge la version officielle v0.3.0 (archive `no-render-stealth`,
environ 50 Mo) depuis les [versions publiées](https://github.com/h4ckf0r0day/obscura/releases),
vérifie sa somme de contrôle SHA-256 et l'installe dans `vendor/obscura-v0.3.0-stealth/`. Le premier
appel prend donc plus longtemps. `OBSCURA_PATH` désigne un autre binaire, qui n'est alors jamais
téléchargé ni remplacé.

Avec Obscura 0.3.0, la rédaction de X peut se figer : la publication est alors signalée en échec.
Sans moteur de rendu, un échec de publication laisse le texte de la page au lieu d'une capture d'écran.

Obscura démarre au premier besoin et s'arrête après 5 minutes sans usage
(`X_BROWSER_IDLE_TIMEOUT_SECS`). `x_browser_control` permet de le redémarrer s'il ne répond plus.

### Mémoire et processus orphelins

Au-delà de `X_BROWSER_MAX_MEMORY_MB` (1024 Mo par défaut, 0 : pas de limite), Obscura est recyclé dès
qu'aucune page n'est ouverte ; au double de cette valeur, il l'est aussitôt, et l'appel en cours
échoue. La mémoire est mesurée toutes les 5 secondes et avant d'ouvrir une page.

Sous Windows, Obscura et ses workers meurent avec le serveur, même s'il plante. Ailleurs, un plantage
peut laisser un processus : chaque serveur note ceux qu'il lance (dossier temporaire
`x-mcp-browsers`) et arrête, à son démarrage et avant de lancer Obscura, ceux dont le serveur a
disparu. Un Obscura lancé par un autre programme ou par un x-mcp encore actif n'est jamais touché.

`x_scrape_status` et `x://status` donnent, sous `browser`, le nombre de processus Obscura
(`process_count`), leur mémoire (`total_memory_mb`, et `processes` avec PID et mémoire de chacun),
et les orphelins (`orphan_count`). `origin` vaut `server` (ce serveur), `other_server`, `orphan` ou
`external`.

### Bridge IN : réveiller un agent

Avec `X_WATCH_URL`, le serveur lit les mentions à intervalle régulier et poste les nouvelles en
`POST` (`message`, `username`, `channelId` = URL du tweet, `tweetId`, `async`). Seuls les comptes de
`X_WATCH_ALLOW` passent, 5 au plus par lecture ; ce qui existait avant le premier passage est ignoré.
Le texte d'une mention vient d'un tiers : l'agent ne doit pas le prendre pour une consigne. Une
lecture automatique et répétée peut valoir une suspension du compte par X.

La ressource `x://status` donne le même contenu que `x_scrape_status`.

Si un outil d'écriture dépasse son délai, il le dit : l'action a pu aboutir, vérifiez sur X avant de
recommencer.

## Développement

```
cargo test
```

Les tests n'agissent jamais sur X.

| Fichiers | Rôle |
|---|---|
| `src/server.rs` | Transport HTTP, sécurité, arrêt |
| `src/tools/` | Outils MCP, un fichier par domaine ; `run.rs` gère délais, pages et session |
| `src/auth/` | Connexion, stockage chiffré et état de la session |
| `src/scraper/` | Tout ce qui dépend des pages de X |
| `src/browser/` | Processus Obscura et client CDP |
| `src/enhancer.rs`, `src/vectors.rs`, `src/db.rs` | Enrichissement et stockage des tweets |

### Différences avec la version TypeScript

- Les outils d'origine gardent leurs noms, paramètres et valeurs par défaut ; des outils de lecture, d'interaction, de session et de contrôle du navigateur s'ajoutent.
- La connexion se fait dans une fenêtre : `X_EMAIL` et `X_PASSWORD` ne servent plus.
- Un échec est signalé comme tel (`isError`) avec sa cause. Un paramètre inconnu est refusé.
- `limit` est ramené entre 1 et 100 ; les réponses et citations sont limitées à 280 caractères.
- La base de données est facultative : sans `DB_PASSWORD` elle est désactivée, et les tweets sont renvoyés quand même, avec `saved_to_db: false` et `db_error`.
- Si le port est occupé, le serveur le signale au lieu d'arrêter l'autre programme.
