import assert from 'node:assert';
import { chooseFor, dayKey, fits, left, matchStatus, pace, schedule } from '../src/plan.js';
const g = (id, playtimeMin = 0, tags = []) => ({ id, playtimeMin, tags });
const today = new Date(2026, 11, 19);
assert(matchStatus('backlog', undefined, g('a', 30)) && !matchStatus('backlog', undefined, g('a', 90)) && !matchStatus('backlog', 'done', g('a')));
assert(matchStatus('playing', 'playing', g('a')) && !matchStatus('playing', undefined, g('a')) && matchStatus(null, 'done', g('a')));
assert.equal(left(g('a', 120), { main: 10 }), 8);
assert.equal(left(g('a', 900), { main: 10 }), 1); // past the average
assert.equal(left(g('a'), null), null); assert.equal(left(g('a'), { main: 5 }, 'endless'), null); assert.equal(left(g('a'), { main: 0, plus: 0, full: 4 }), 4);
assert.equal(pace({ '2026-12-19': { a: 200 }, '2026-12-01': { a: 60, b: 20 }, '2026-10-01': { a: 999 } }, today), 10);
assert.equal(pace({}, today), 0);
// 1 h a day: 10 h then 5 h; the third is unknown, so is everything after it
const q = schedule([g('a'), g('b', 60), g('c'), g('d')], { hltb: { a: { main: 10 }, b: { main: 6 }, d: { main: 2 } }, status: () => undefined, perDay: 60, today });
assert.deepEqual(q.map((x) => x.end && dayKey(x.end)), ['2026-12-29', '2027-01-03', null, null]);
assert.equal(schedule([g('a')], { hltb: { a: { main: 10 } }, status: () => undefined, perDay: 0, today })[0].end, null);
assert.equal(fits(g('a', 60, ['RPG']), { main: 2 }, undefined, 60).why, 'finish');
// 120 h in a 5 h story: an online game, never "nearly finished"
assert.equal(fits(g('a', 7200, ['Coop']), { main: 5 }, undefined, 30), null);
assert.equal(fits(g('a', 7200, ['Tir']), { main: 5 }, undefined, 60).why, 'short');
assert.equal(fits(g('a', 330, ['RPG']), { main: 5 }, undefined, 30).why, 'finish', 'a little past the average');
assert.equal(fits(g('a', 0, ['Roguelite']), { main: 30 }, undefined, 30).why, 'short');
assert.equal(fits(g('a', 0, ['RPG', 'Puzzle']), { main: 30 }, undefined, 60), null);
assert.equal(fits(g('a', 0, ['RPG']), null, undefined, 240).why, 'long');
const pool = [g('rpg', 0, ['RPG']), g('rogue', 0, ['Roguelite']), g('puzzle', 0, ['Puzzle']), g('end', 120, ['RPG']), g('over', 0, ['Puzzle'])];
const o = { hltb: { end: { main: 2.5 } }, status: (x) => ({ over: 'done' }[x.id]), queue: ['puzzle'], min: 60 }, seen = new Set();
assert.deepEqual([1, 2, 3].map(() => chooseFor(pool, o, seen, () => 0).game.id), ['puzzle', 'end', 'rogue'], 'queue, then what can be finished, then short runs');
assert.equal(chooseFor(pool, o, seen, () => 0).game.id, 'puzzle', 'starts over');
{ // every short game gets its turn, whatever was played for hundreds of hours
  const l = [g('coop', 18000, ['Coop']), g('online', 7200, ['Tir']), g('rogue', 0, ['Roguelite']), g('puzzle', 0, ['Puzzle'])], n = {};
  for (let i = 0; i < 400; i++) { const id = chooseFor(l, { hltb: { coop: { main: 8 }, online: { main: 5 } }, status: () => undefined, min: 30 }, new Set(), () => (i % 40) / 40).game.id; n[id] = (n[id] || 0) + 1; }
  assert.deepEqual(Object.keys(n).sort(), ['online', 'puzzle', 'rogue']); assert(Math.max(...Object.values(n)) < 200, JSON.stringify(n));
}
assert.equal(chooseFor([pool[0]], o, new Set()).game, null);
console.log('plan ok');
