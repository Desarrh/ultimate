// Statuses, saved views, "play next" queue and free time. Pure (no DOM), tested by tests/plan.mjs.

export const STATUSES = ['playing', 'done', 'paused', 'dropped', 'endless'];
export const STARTED = 60; // minutes: under this, a game without a status is still in the backlog

/** Status wanted by a view: one of STATUSES, or 'backlog' = no status and not really started. */
export const matchStatus = (want, st, g) => (!want ? true : want === 'backlog' ? !st && g.playtimeMin < STARTED : st === want);

const story = (h) => (h && !h.err ? h.main || h.plus || h.full : 0);
/** Hours left in the story, from the average durations. null: unknown (or nothing to finish). */
export function left(g, h, st) {
  const ref = story(h);
  if (!ref || st === 'endless') return null;
  // past the average and still not finished: about a tenth left
  return Math.max(ref - g.playtimeMin / 60, ref * 0.1);
}

/** Minutes played per day lately: the last 28 days, 0 without any play. `days`: "2026-12-19" → { id: minutes }. */
export function pace(days, today = new Date(), span = 28) {
  let m = 0;
  for (let i = 0; i < span; i++) m += dayTotal(days[dayKey(addDays(today, -i))]);
  return m / span;
}
export const dayTotal = (d) => Object.values(d || {}).reduce((s, v) => s + v, 0);
export const dayKey = (d) => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
export const addDays = (d, n) => new Date(d.getFullYear(), d.getMonth(), d.getDate() + n);

/**
 * The queue, one game after the other: hours left and date each one should be finished.
 * `perDay`: minutes a day. A game of unknown length has no date, nor do the ones after it.
 */
export function schedule(queue, { hltb, status, perDay, today = new Date() }) {
  let h = 0, known = perDay > 0;
  return queue.map((g) => {
    const l = left(g, hltb[g.id], status(g));
    if (l === null) known = false; else h += l;
    const n = Math.ceil((h * 60) / perDay);
    return { g, left: l, end: known && n < 3650 ? addDays(today, n) : null };
  });
}

const SHORT = ['Roguelite', 'Puzzle', 'Course', 'Rythme', 'Tir', 'Incrémental', 'Plateformes', 'Chill'];
const LONG = ['RPG', 'Monde ouvert', 'Stratégie', 'Survie', 'Construction', 'Simulation'];

/**
 * How well a game fits `min` free minutes, or null if it does not: { score, why }.
 * `why`: 'finish' (what is left fits), 'short' (played in short runs), 'long' (worth a long evening).
 */
export function fits(g, h, st, min) {
  const l = left(g, h, st);
  // far past the average, the story says nothing any more (online games, replays): never "nearly finished"
  if (l !== null && g.playtimeMin / 60 <= story(h) * 1.25 && l * 60 <= min) return { score: 3, why: 'finish', left: l };
  const has = (list) => g.tags.find((t) => list.includes(t));
  if (min <= 60) { const t = has(SHORT); return t && !has(['RPG', 'Stratégie']) ? { score: 2, why: 'short', tag: t } : null; }
  if (min >= 180) { const t = has(LONG); return t ? { score: 2, why: 'long', tag: t } : null; }
  return { score: 1, why: '' };
}

/**
 * Suggestion for `min` free minutes among `games`: { game, fit } or { game: null }. What fits best first, with a
 * push for the queue and the games being played; no repeat until everything was seen (`seen`: a Set, updated).
 */
export function chooseFor(games, { hltb, status, queue = [], min }, seen = new Set(), rnd = Math.random) {
  const all = games.map((g) => ({ g, fit: ['done', 'dropped'].includes(status(g)) ? null : fits(g, hltb[g.id], status(g), min) })).filter((x) => x.fit);
  if (!all.length) return { game: null };
  let rest = all.filter((x) => !seen.has(x.g.id));
  if (!rest.length) { seen.clear(); rest = all; }
  const rank = (x) => x.fit.score + (queue.includes(x.g.id) ? 2 : 0) + (status(x.g) === 'playing' ? 1 : 0) + (x.g.installed ? 0.5 : 0);
  const best = Math.max(...rest.map(rank)), tie = rest.filter((x) => rank(x) === best);
  const { g, fit } = tie[Math.min(tie.length - 1, Math.floor(rnd() * tie.length))];
  seen.add(g.id);
  return { game: g, fit };
}
