# X MCP

**X (Twitter) entre les mains de votre IA. Sans API, gratuit, illimité.**

[Site web](https://deamondev888.github.io/x-mcp/) · [Démarrer](#démarrer-en-3-étapes)

X MCP permet à votre assistant d'utiliser X comme vous le feriez, avec votre propre compte, comme
aucun autre serveur MCP ne le fait.

- **Lire et scraper** : fil d'accueil, recherche, profils, listes, réponses, notifications.
- **Agir et automatiser** : publier, répondre, aimer, repartager, suivre, gérer vos listes.
- **Lancer un agent autonome** : en 2 clics, avec l'agent X de Swarm Control dans MCP Control.

Pas de clé, pas d'abonnement développeur : vous vous connectez une fois, votre IA fait le reste.

![X MCP dans la Boutique de MCP Control](docs/images/boutique-x-mcp.png)

![Le modèle d'agent « x » de Swarm Control, dans le studio de création de MCP Control](docs/images/swarm-agent-x.png)

Sous le capot : un serveur écrit en Rust, qui pilote le navigateur sans tête
[Obscura](https://github.com/h4ckf0r0day/obscura) **toujours en mode stealth**.

> Automatiser X peut enfreindre ses conditions d'utilisation et mener à une restriction ou à une
> suspension du compte. Les actions sont réelles et immédiates.

## Règles

- **Jamais l'API officielle de X** : ne pas la proposer ni l'ajouter.
- **Obscura seulement** pour piloter X : sans tête, léger, écrit en Rust, téléchargé par le serveur.
  Ni Chrome ni Edge ne pilotent X.
- **Stealth toujours actif** : aucun réglage ne le retire ([docs/STEALTH.md](docs/STEALTH.md)).
- **Secrets jamais affichés** : ni `.env`, ni la session.
- **Pas de succès supposé** : une action non confirmée est signalée comme un échec.

## État au 2026-12-31

X sert à certains comptes une nouvelle interface web. x-mcp pilote les deux ; les tests locaux les
imitent, et voici ce qui a été essayé sur X avec la nouvelle :

| Outils | Essai sur X (nouvelle interface) |
|---|---|
| Fil d'accueil, profil, liste, recherche, tweet et réponses, notifications | Vérifiés |
| Fiche d'un compte, abonnés, abonnements | Vérifiés |
| Suivre, se désabonner, sourdine, blocage et leur annulation | Vérifiés |
| Lire les listes et leurs membres, ajouter (aussi en groupe) et retirer un membre | Vérifiés |
| État, session (`verify`), redémarrage du navigateur | Vérifiés |
| J'aime et son retrait | Vérifiés |
| Créer (privée), renommer, supprimer une liste | Vérifiés |
| Repartage et annulation | Vérifiés |
| Publier un tweet avec image | Vérifié |
| Répondre, citer | Saisie vérifiée, **envoi non essayé** |
| Supprimer un tweet, modifier le profil | Non essayés |
| `x_auth_login`, `x_auth_logout`, bridge des mentions | Non essayés |
| Signets, épinglage, analytics tweet, DM | Ajoutés en 3.5.0, non essayés en direct |

Les libellés français de la nouvelle interface et les demandes d'abonnement à un compte protégé ne
sont pas vérifiés non plus. Avec l'ancienne interface, X renvoyait à ce navigateur un résultat vide à
la publication d'un tweet et refusait la modification du profil.

## Démarrer en 3 étapes

### 1. Installer

**Le plus simple :** ouvrez la Boutique de [MCP Control](https://github.com/DeamonDev888/mcp-control),
cherchez **X MCP**, cliquez **Installer**.

**Sans MCP Control**, sous Windows, depuis le dossier du projet :

```
copy .env.example .env
bin\launch.bat
```

Il faut alors Rust 1.89 ou plus récent.

**Sans compiler :** les binaires de la dernière version, construits par la CI
([toutes les versions](https://github.com/DeamonDev888/x-mcp/releases/latest)) :

| Système | Fichier |
|---|---|
| Windows (x86_64) | [`x-mcp-windows-x86_64.exe`](https://github.com/DeamonDev888/x-mcp/releases/latest/download/x-mcp-windows-x86_64.exe) |
| Linux (x86_64) | [`x-mcp-linux-x86_64`](https://github.com/DeamonDev888/x-mcp/releases/latest/download/x-mcp-linux-x86_64) |
| macOS (Apple Silicon) | [`x-mcp-macos-aarch64`](https://github.com/DeamonDev888/x-mcp/releases/latest/download/x-mcp-macos-aarch64) |
| macOS (Intel) | [`x-mcp-macos-x86_64`](https://github.com/DeamonDev888/x-mcp/releases/latest/download/x-mcp-macos-x86_64) |

Sommes de contrôle : [`SHA256SUMS.txt`](https://github.com/DeamonDev888/x-mcp/releases/latest/download/SHA256SUMS.txt).
Vous pouvez aussi faire `cargo install litemcp-x` (les versions publiées avant la 3.2.0 n'ont pas le
stealth obligatoire).

Le script compile le programme s'il n'existe pas encore, puis sert sur `http://localhost:3142/mcp`
(`--port` ou `FASTMCP_PORT` pour en changer). Après une modification du code, recompilez avec
`cargo build --release`. PostgreSQL avec pgvector est facultatif, pour enregistrer les tweets.

### 2. Se connecter à X

Dites à votre IA : **« connecte-moi à X »**. Une fenêtre Chrome ou Edge s'ouvre (elle ne sert qu'à
cela, jamais à piloter X), vous vous connectez vous-même, elle se referme. Le programme ne voit jamais
votre mot de passe. Les autres façons de se connecter sont [plus bas](#se-connecter-à-x).

### 3. Brancher votre IA

Avec Hermes (port `3170` si installé par MCP Control, `3142` avec `launch.bat`) :

```
hermes mcp add x --url http://localhost:3142/mcp
```

Avec la CLI d'Antigravity :

```
agy mcp add x http://localhost:3142/mcp
```

Puis demandez par exemple : « Réponds à mon fil X. »

Pour que votre agent sache bien se servir du serveur, donnez-lui aussi le skill
[`skills/x-mcp`](skills/x-mcp/SKILL.md) : copiez ce dossier dans celui de ses skills
(`~/.claude/skills/` pour Claude Code).

## Obscura

Obscura est une dépendance, rien à installer. S'il manque, le serveur télécharge au premier besoin la
version officielle v0.3.0 `no-render-stealth` (environ 50 Mo) depuis les
[versions publiées](https://github.com/h4ckf0r0day/obscura/releases), vérifie sa somme SHA-256 et
l'installe dans `vendor/obscura-v0.3.0-stealth/`. `OBSCURA_PATH` désigne un autre binaire, qui n'est
alors jamais téléchargé ni remplacé, et qui peut ne pas offrir le stealth complet.

Le serveur complète dans chaque page les API Web qui manquent ou sont bouchonnées dans Obscura
(`src/browser/compat.js` : `PerformanceNavigationTiming`, `Element.prototype.animate` /
`getComputedStyle`) afin d'éviter les refus côté navigateur (voir
[docs/STEALTH.md](docs/STEALTH.md)).

Obscura démarre au premier besoin et s'arrête après 5 minutes sans usage
(`X_BROWSER_IDLE_TIMEOUT_SECS`). `x_browser_control` permet de le redémarrer.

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

### Diagnostic

`x_scrape_status` donne aussi, sous `diagnostic`, sans démarrer le navigateur ni contacter X : la
version d'Obscura, le type de stealth du binaire (`full`, `tracker_blocking_only` ou `unknown`), les
API que x-mcp ajoute aux pages (`compat_apis`), celles que des erreurs signalent comme manquantes
(`missing_apis`) et les dernières erreurs JavaScript (`recent_js_errors`). Ces erreurs sont aussi
écrites dans le journal au niveau `warn`, sans paramètres d'URL ni valeurs ressemblant à un secret.

Si la page de X n'est pas reconnue, l'outil le dit et précise l'interface vue.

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

Avec Hermes : `hermes mcp add x --url http://localhost:3142/mcp`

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
| `scrape_x_notifications` | `tab?` (`"mentions"` ou `"all"`), `limit?` (10), `mentions_only?` (true), `save_to_db?` (false) |
| `list_x_bookmarks` | `limit?` (10), `save_to_db?` (false) — signets `/i/bookmarks` |
| `get_x_tweet_analytics` | `tweet_id` — vues/impressions, J'aime, reposts, réponses, citations, signets |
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
| `update_x_profile` | `name?`, `bio?`, `location?`, `website?`, `avatar_path?`, `banner_path?` |
| `mute_x_user`, `unmute_x_user` | `username` |
| `block_x_user`, `unblock_x_user` | `username` |
| `post_x_tweet` | `content`, `media_path?` |
| `reply_to_x_tweet`, `quote_x_tweet` | `tweet_id`, `content` |
| `delete_x_tweet` | `tweet_id` |
| `pin_x_tweet`, `unpin_x_tweet` | `tweet_id` |
| `like_x_tweet`, `unlike_x_tweet` | `tweet_id` |
| `retweet_x_tweet`, `unretweet_x_tweet` | `tweet_id` |
| `bookmark_x_tweet`, `unbookmark_x_tweet` | `tweet_id` |
| `follow_x_user`, `unfollow_x_user` | `username` |
| `list_x_dms` | `limit?` (20) — boîte de réception `/messages` |
| `send_x_dm` | `username`, `content` |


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
| `src/browser/` | Obscura : téléchargement, stealth, compatibilité, mémoire, client CDP |
| `src/enhancer.rs`, `src/vectors.rs`, `src/db.rs` | Enrichissement et stockage des tweets |

### Différences avec la version TypeScript

- Les outils d'origine gardent leurs noms, paramètres et valeurs par défaut ; des outils de lecture, d'interaction, de session et de contrôle du navigateur s'ajoutent.
- La connexion se fait dans une fenêtre : `X_EMAIL` et `X_PASSWORD` ne servent plus.
- Un échec est signalé comme tel (`isError`) avec sa cause. Un paramètre inconnu est refusé.
- `limit` est ramené entre 1 et 100 ; les réponses et citations sont limitées à 280 caractères.
- La base de données est facultative et désactivée par défaut (`DB_ENABLED=false`) : sans `DB_ENABLED=true` (et `DB_PASSWORD`), les tweets sont renvoyés quand même, avec `saved_to_db: false` et `db_error` si l'enregistrement est demandé.
- Si le port est occupé, le serveur le signale au lieu d'arrêter l'autre programme.
