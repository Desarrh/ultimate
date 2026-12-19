// The same game owned on several stores: shown once, with a default copy. Pure (no DOM), tested by tests/copies.mjs.
// Two copies are the same game only when everything agrees: same name to the letter (case, accents and
// punctuation aside), same Steam page, one copy per store. Anything else stays separate.

/** "The Witcher® 3: Wild Hunt" → "thewitcher3wildhunt". Edition words and numbers are kept: they make another game. */
export const sameName = (n) => String(n || '').normalize('NFD').replace(/[\u0300-\u036f™®©]/g, '').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '');

/** Best copy when none was chosen: installed, then most played, then Steam. */
const better = (a, b) => b.installed - a.installed || b.playtimeMin - a.playtimeMin || (b.source === 'steam') - (a.source === 'steam');

/**
 * @param games every game known, one entry per store
 * @param o `{ skip(g), pref }` — `skip`: never grouped (hidden, demo, extra…); `pref`: ids chosen as default copy
 * @returns the games to show. A grouped one is its default copy plus `copies` (all of them, default first), with the
 *   playtime added up and the latest session.
 */
export function groupCopies(games, { skip = () => false, pref = [] } = {}) {
  const groups = new Map();
  for (const g of games) {
    // games added by hand were added on purpose: never folded into another one
    const k = g.source !== 'pc' && g.steamAppid && sameName(g.name) && !skip(g) ? `${g.steamAppid}|${sameName(g.name)}` : null;
    if (k) { if (groups.has(k)) groups.get(k).push(g); else groups.set(k, [g]); }
  }
  const main = new Map(), folded = new Set(), chosen = new Set(pref);
  for (const l of groups.values()) {
    if (l.length < 2 || new Set(l.map((g) => g.source)).size !== l.length) continue; // twice on one store: not clear, left as is
    const c = [...l].sort((a, b) => chosen.has(b.id) - chosen.has(a.id) || better(a, b));
    c.slice(1).forEach((g) => folded.add(g.id));
    main.set(c[0].id, {
      ...c[0], copies: c,
      playtimeMin: c.reduce((s, g) => s + g.playtimeMin, 0),
      recentMin: c.reduce((s, g) => s + (g.recentMin || 0), 0),
      lastPlayed: Math.max(...c.map((g) => g.lastPlayed)),
    });
  }
  return main.size ? games.filter((g) => !folded.has(g.id)).map((g) => main.get(g.id) || g) : games;
}
