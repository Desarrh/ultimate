// Calendar of the last 365 days and month / year recaps. Pure (no DOM), tested by tests/recap.mjs.
// `days`: "2026-12-19" → { gameId: minutes }, from activity.rs.
import { addDays, dayKey, dayTotal } from './plan.js';

/** 0 (nothing) to 4: under 30 min, under 1 h 30, under 3 h, more. */
export const level = (m) => (!m ? 0 : m < 30 ? 1 : m < 90 ? 2 : m < 180 ? 3 : 4);

/** The last 365 days, oldest first, from the Monday before: [{ key, date, min, level }] (null before the start). */
export function calendar(days, today = new Date(), span = 365) {
  const start = addDays(today, 1 - span);
  const pad = (start.getDay() + 6) % 7; // Monday first
  return [...Array(pad).fill(null), ...Array.from({ length: span }, (_, i) => {
    const date = addDays(start, i), key = dayKey(date), min = dayTotal(days[key]);
    return { key, date, min, level: level(min) };
  })];
}

/** Longest run of days in a row, among sorted "YYYY-MM-DD" keys. */
function streak(keys) {
  let best = 0, n = 0, next = '';
  for (const k of keys) {
    n = k === next ? n + 1 : 1; best = Math.max(best, n);
    const [y, m, d] = k.split('-').map(Number); next = dayKey(new Date(y, m - 1, d + 1));
  }
  return best;
}

/**
 * Figures of a month ("2026-12") or a year ("2026"); `byId(id)` → the game, or undefined if it is gone
 * (its time still counts in the total). `done`: { gameId: unix seconds it was finished }. `since`: days that hold
 * several evenings (see activity.rs), never a record. `from`: first day of the log when the period began before it.
 */
export function recap(days, period, { byId, done = {}, since = {} }) {
  const keys = Object.keys(days).filter((k) => k.startsWith(period + '-') && dayTotal(days[k]) > 0).sort();
  const games = new Map();
  let total = 0, best = null;
  for (const k of keys) {
    const m = dayTotal(days[k]); total += m;
    if (!since[k] && (!best || m > best.min)) best = { key: k, min: m };
    for (const [id, v] of Object.entries(days[k])) { const g = byId(id), key = g?.id || id; games.set(key, (games.get(key) || 0) + v); }
  }
  // discovered: no play before, and (nearly) all its time is in this log, which may be younger than the game
  const before = new Set(), logged = new Map();
  for (const [k, d] of Object.entries(days)) for (const [id, v] of Object.entries(d)) {
    const key = byId(id)?.id || id;
    if (k < period) before.add(key);
    logged.set(key, (logged.get(key) || 0) + v);
  }
  const first = Object.keys(days).filter((k) => dayTotal(days[k]) > 0).sort()[0] || '';
  const top = [...games].map(([id, min]) => ({ g: byId(id), min })).filter((x) => x.g).sort((a, b) => b.min - a.min);
  const tags = {};
  for (const { g, min } of top) { const t = g.tags.find((x) => !['Solo', 'Multijoueur', 'Coop', 'Action', 'Aventure'].includes(x)) || g.tags[0]; if (t) tags[t] = (tags[t] || 0) + min; }
  return {
    from: first.startsWith(period + '-') && first > (period + '-01-01').slice(0, 10) ? first : null,
    total, days: keys.length, best, top, count: games.size, streak: streak(keys),
    fresh: top.filter(({ g }) => !before.has(g.id) && g.playtimeMin <= logged.get(g.id) * 1.1 + 5).map((x) => x.g),
    genres: Object.entries(tags).sort((a, b) => b[1] - a[1]),
    done: Object.entries(done).filter(([, ts]) => ts && dayKey(new Date(ts * 1000)).startsWith(period + '-')).map(([id]) => byId(id)).filter(Boolean),
  };
}

/** The period before: "2026-01" → "2025-12", "2026" → "2025". */
export function shift(period, n) {
  if (period.length === 4) return String(+period + n);
  const [y, m] = period.split('-').map(Number), d = new Date(y, m - 1 + n, 1);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}`;
}
