// "What should I play?": a game not played yet (or barely), never the same one twice until every candidate
// was seen. Pure functions (no DOM): the page gives the games, the options and what was already seen.

export const BARELY = 60; // minutes: under this, a game counts as "barely played"
const NEGLECTED = 10; // with nothing unplayed left: the 10 games left alone for the longest time
const NOISE = ['Logiciel', 'Démo', 'Extra', 'Solo', 'Multijoueur'];

/** Games that may be suggested: a real game, not ruled out, installed unless asked otherwise, with the tag if one is chosen. */
export function eligible(games, { isGame, skip = [], uninstalled = false, tag = '' }) {
  const out = new Set(skip);
  return games.filter((g) => isGame(g) && !out.has(g.id) && (uninstalled || g.installed) && (!tag || g.tags.includes(tag)));
}

/** Genres worth a filter: the tags already on the games (no extra request), most common first. */
export function genres(games, opts) {
  const n = {};
  for (const g of eligible(games, { ...opts, tag: '' })) for (const t of g.tags) if (!NOISE.includes(t)) n[t] = (n[t] || 0) + 1;
  return Object.entries(n).filter(([, c]) => c >= 2).sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).slice(0, 12).map(([t]) => t);
}

/**
 * Next suggestion. `seen`: ids already shown (a Set, returned updated). `rnd`: () => [0, 1).
 * Returns { game, why: 'new' | 'barely' | 'neglected', seen, wrapped } or { game: null, empty: 'none' | 'skipped' }.
 */
export function choose(games, opts, seen = new Set(), rnd = Math.random) {
  const all = eligible(games, opts);
  if (!all.length) {
    const ruledOut = (opts.skip || []).length && eligible(games, { ...opts, skip: [] }).length;
    return { game: null, empty: ruledOut ? 'skipped' : 'none', seen };
  }
  const fresh = all.filter((g) => g.playtimeMin < BARELY);
  const pool = fresh.length ? fresh : [...all].sort((a, b) => a.lastPlayed - b.lastPlayed).slice(0, NEGLECTED);
  // installed games first; the others only when nothing installed is left to see
  const groups = [pool.filter((g) => g.installed), pool.filter((g) => !g.installed)];
  let wrapped = false;
  let left = groups.map((l) => l.filter((g) => !seen.has(g.id))).find((l) => l.length);
  if (!left) {
    wrapped = true;
    const last = [...seen].pop(); // starting over: not the one that was just shown, unless it is the only one
    seen = new Set([...seen].filter((id) => !pool.some((g) => g.id === id)));
    left = groups.map((l) => l.filter((g) => g.id !== last)).find((l) => l.length) || groups.find((l) => l.length);
  }
  const game = left[Math.min(left.length - 1, Math.floor(rnd() * left.length))];
  const why = !fresh.length ? 'neglected' : game.playtimeMin === 0 && !game.lastPlayed ? 'new' : 'barely';
  return { game, why, seen: new Set(seen).add(game.id), wrapped };
}
