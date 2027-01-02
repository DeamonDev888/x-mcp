//! JavaScript run inside X's pages. Values always arrive as the function argument.

/// Helpers prepended to the functions below. `text` keeps emoji, which X renders as `<img alt>`.
macro_rules! lib {
    () => {
        r#"
const text = (n) => {
  if (!n || /^(SCRIPT|STYLE)$/i.test(n.nodeName)) return '';
  if (n.nodeType === 3) return n.nodeValue;
  if (n.nodeName === 'IMG') return n.getAttribute('alt') || '';
  if (n.nodeName === 'BR') return '\n';
  return Array.from(n.childNodes, text).join('');
};
const status = (a) => {
  const m = ((a && a.getAttribute('href')) || '').match(/^(?:https?:\/\/[^\/]+)?\/([^\/?#]+)\/status\/(\d+)/);
  return m && { handle: m[1], id: m[2], link: a };
};
// Not part of a tweet quoted in the article: the newer interface frames those.
const mine = (article, n) => n.closest('article, [data-slot="embedded-tweet-frame"]') === article;
// The permalink of the tweet itself: its time link first, since a quoted tweet may add others.
// The newer interface gives the tweet of a status page no `<time>`, only a link below its text.
const own = (article) => {
  const time = article.querySelector('time');
  const links = [time && time.closest('a'), article.querySelector('a[id$="-time"]'),
    ...[...article.querySelectorAll('a[href*="/status/"]')].filter((a) => mine(article, a))];
  for (const a of links) { const s = status(a); if (s) return s; }
  return null;
};
"#
    };
}

/// Tweets on screen. Signed in, articles carry `data-testid="tweet"`. Signed out they do not,
/// and the parts of a tweet have ids sharing a prefix: `<p>-time`, `<p>-author`, `<p>-text`.
///
/// Signed in, X may replace the words of a tweet with a machine translation, some seconds after
/// showing it, until "Show original" is clicked. While such a button is on screen, clicks it and
/// returns `null` instead, unless the argument says to read the page as it is. Both in one call,
/// so that no translation can arrive in between.
pub const EXTRACT: &str = concat!(
    "(asIs) => {",
    lib!(),
    r#"
  let articles = [...document.querySelectorAll('article[data-testid="tweet"]')];
  if (!articles.length) articles = [...document.querySelectorAll('article')];
  const translated = [...document.querySelectorAll('article button, article [role="button"]')]
    .filter((b) => /^(Show original|Afficher l.original|Voir l.original)$/i.test(b.textContent.trim()));
  if (translated.length && !asIs) {
    translated.forEach((b) => b.click());
    return null;
  }
  const out = [];
  for (const el of articles) {
    if (el.parentElement && el.parentElement.closest('article')) continue;
    const me = own(el);
    if (!me) continue;
    const avatarLink = el.querySelector('[data-testid="Tweet-User-Avatar"] a');
    let handle = me.handle;
    if (handle === 'i' && avatarLink) handle = avatarLink.getAttribute('href').split('/').filter(Boolean)[0] || '';
    const part = (name) => {
      const m = me.link.id.match(/^(.+)-time$/);
      return m && document.getElementById(m[1] + '-' + name);
    };
    const time = el.querySelector('time[datetime]');
    const all = (css) => [...el.querySelectorAll(css)].filter((n) => mine(el, n));
    // That same tweet has neither `lang` nor test id on its text; its author's name is in a link.
    const body = part('author') ? part('text') : all('[data-testid="tweetText"], div[lang]')[0]
      || (!time && all('div[dir="auto"]').find((n) => !n.closest('a, button')));
    const user = el.querySelector('[data-testid="User-Name"]') || part('author')
      || el.querySelector(`a[href="/${handle}"] div[dir="auto"]`);
    const name = user ? text(user.querySelector('a') || user).split('\n')[0].trim() : '';
    const avatar = el.querySelector('img[src*="profile_images"]');
    const media = [...el.querySelectorAll('img[src], video[poster]')]
      .map((m) => m.getAttribute(m.nodeName === 'VIDEO' ? 'poster' : 'src'))
      .filter((u) => /pbs\.twimg\.com\/(media|card_img|ext_tw_video_thumb|amplify_video_thumb|tweet_video_thumb)/.test(u));
    out.push({
      id: me.id, handle, name, content: text(body).trim(),
      avatar: avatar && avatar.getAttribute('src'),
      time: time && time.getAttribute('datetime'),
      media: [...new Set(media)],
    });
  }
  return out;
}"#
);

/// What the page is showing. Notices are matched on whole lines, outside tweets, so that a
/// post merely mentioning them does not count; those about the session also need the URL or
/// the page's structure to agree.
pub const STATE: &str = r#"() => {
  const has = (css) => !!document.querySelector(css);
  const { href: url, pathname: path } = location, title = document.title;
  const body = document.body;
  const signedIn = has('[data-testid="SideNav_AccountSwitcher_Button"], [data-testid="AppTabBar_Home_Link"], [data-testid="AppTabBar_Profile_Link"], [data-testid="SideNav_NewTweet_Button"], a[href="/notifications"]');
  const loginForm = has('a[href*="mode=login"], a[href^="/login"], a[href*="/i/flow/login"], [data-testid="loginButton"], input[autocomplete^="username"], input[name="password"]');
  const tweets = document.querySelectorAll('article').length;
  const notifications = document.querySelectorAll('[data-testid="notification"]').length;
  const split = (s) => (s || '').split('\n').map((l) => l.trim()).filter(Boolean);
  const inTweets = new Set([...document.querySelectorAll('article')].flatMap((a) => split(a.innerText)));
  const lines = split(body && body.innerText).filter((l) => !inTweets.has(l));
  const line = (re) => lines.find((l) => re.test(l));
  // The new interface's `innerText` has no line breaks in Obscura: what the page says about
  // its content is also read element by element. Not used for the session's own state, which
  // another user's text must not be able to fake.
  const blocks = [...document.querySelectorAll('body *')]
    .filter((e) => !e.closest('article, script, style')
      && [...e.childNodes].some((c) => c.nodeType === 3 && c.textContent.trim()))
    .map((e) => e.textContent.trim().slice(0, 200));
  const said = (re) => line(re) || blocks.find((l) => re.test(l));
  const locked = /^\/account\/(access|unlock|verify)|\/(verify[-_]identity|identity[-_]verification)\b/.test(path);
  const lockText = line(/^(Your account has been locked|Votre compte a été (verrouillé|bloqué)|Verify your identity|Confirmez votre identité|Vérifiez votre identité)/i);
  const ownSuspension = line(/^(Your account (is|has been) (permanently )?suspended|Votre compte (est|a été) (définitivement )?suspendu)/i);
  const kinds = [
    ['missing', /^(This account doesn.t exist|Ce compte n.existe pas|Hmm.{0,5}this page doesn.t exist|Hmm.{0,5}cette page n.existe pas)/i],
    ['suspended', /^(Account suspended|Compte suspendu)/i],
    ['protected', /^(These (posts|tweets) are protected|Ces (posts|tweets) sont protégés)/i],
    ['error', /^(Something went wrong|Un problème est survenu|Une erreur s.est produite)/i],
    ['empty', /^(No results for|Aucun résultat pour|Nothing to see here|Il n.y a rien à voir|Rien à voir ici|0 posts?$|@?\w+ hasn.t posted|@?\w+ n.a (encore )?rien posté)/i],
  ];
  const rate = !tweets && said(/^(Too many requests|Rate limit exceeded|Trop de requêtes)/i);
  let notice = null;
  if (/Just a moment|Un instant/.test(title)) notice = { kind: 'challenge', text: title };
  else if (locked || (lockText && !signedIn && !loginForm && !tweets)) notice = { kind: 'locked', text: lockText || title };
  else if (ownSuspension && (signedIn || /^\/account\/suspended/.test(path))) notice = { kind: 'ownsuspended', text: ownSuspension };
  else if (loginForm && !signedIn && (path === '/' || /\/login\b/.test(path) || /[?&]mode=login/.test(url))) notice = { kind: 'login', text: title };
  else if (rate) notice = { kind: 'rate', text: rate };
  else for (const [kind, re] of kinds) {
    const found = said(re);
    if (found) { notice = { kind, text: found.slice(0, 200) }; break; }
  }
  if (!notice && has('[data-testid="emptyState"]')) notice = { kind: 'empty', text: '' };
  const profile = document.querySelector('a[data-testid="AppTabBar_Profile_Link"], a[aria-label="Profile"], a[aria-label="Profil"]');
  const handle = signedIn && profile ? (profile.getAttribute('href') || '').match(/^(?:https?:\/\/[^\/]+)?\/(\w{1,15})$/) : null;
  return { url, title, notice, tweets, notifications, signed_in: signedIn, signed_out: loginForm && !signedIn, handle: handle && handle[1] };
}"#;

/// `(article, id)`: is this the tweet `id`, as opposed to its parent or a reply?
pub const IS_TWEET: &str = concat!(
    "(el, id) => {",
    lib!(),
    "const s = own(el); return !!s && s.id === id; }"
);

pub const TEXT: &str = concat!("(el) => {", lib!(), "return text(el); }");

/// Marks toasts already on screen so that they are not taken for the answer to the next action.
pub const FORGET_TOASTS: &str = r#"() => {
  document.querySelectorAll('[data-testid="toast"]').forEach((t) => t.setAttribute('data-seen', ''));
  return null;
}"#;

pub const TOAST: &str = concat!(
    "() => {",
    lib!(),
    r#"
  const toasts = [...document.querySelectorAll('[data-testid="toast"]:not([data-seen])')];
  if (!toasts.length) return null;
  const s = status(toasts.map((t) => t.querySelector('a[href*="/status/"]')).find(Boolean));
  return { text: toasts.map(text).join(' ').replace(/\s+/g, ' ').trim(), post: s && `/${s.handle}/status/${s.id}` };
}"#
);

/// Non-tweet notification rows on `/notifications` (likes, reposts, follows, quotes…).
pub const EXTRACT_NOTIFICATIONS: &str = concat!(
    "() => {",
    lib!(),
    r#"
  const cells = [...document.querySelectorAll('[data-testid="notification"]')];
  const out = [];
  for (const cell of cells) {
    if (cell.closest('article')) continue;
    const raw = text(cell).replace(/\s+/g, ' ').trim();
    if (!raw) continue;
    const lower = raw.toLowerCase();
    let kind = 'other';
    if (/(liked|a aimé|ont aimé|j'aime)/.test(lower)) kind = 'like';
    else if (/(reposted|retweeted|a reposté|ont reposté|a retweeté)/.test(lower)) kind = 'repost';
    else if (/(followed you|vous suit|vous suivent|s'est abonné|se sont abonnés)/.test(lower)) kind = 'follow';
    else if (/(quoted|a cité|ont cité)/.test(lower)) kind = 'quote';
    else if (/(replied|a répondu|ont répondu)/.test(lower)) kind = 'reply';
    const actors = [];
    for (const a of cell.querySelectorAll('a[href]')) {
      const h = (a.getAttribute('href') || '').replace(/^https?:\/\/[^/]+/, '').split(/[?#]/)[0];
      const m = h.match(/^\/([A-Za-z0-9_]{1,15})$/);
      if (m && !['home', 'explore', 'search', 'notifications', 'messages', 'i', 'settings'].includes(m[1].toLowerCase())) {
        if (!actors.some((x) => x.toLowerCase() === m[1].toLowerCase())) actors.push(m[1]);
      }
    }
    const s = [...cell.querySelectorAll('a[href*="/status/"]')].map(status).find(Boolean);
    out.push({
      kind,
      text: raw.slice(0, 500),
      actors,
      tweet_id: s ? s.id : null,
      tweet_url: s ? `https://x.com/${s.handle}/status/${s.id}` : null,
    });
  }
  return out;
}"#
);
