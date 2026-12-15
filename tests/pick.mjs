// "What should I play?": which games are suggested, in which order, never twice in a row.
import assert from 'node:assert/strict';
import { choose, eligible, genres } from '../src/pick.js';

const G = (id, o = {}) => ({ id, name: id, installed: true, tags: [], playtimeMin: 0, lastPlayed: 0, ...o });
const isGame = (g) => !g.tags.includes('Logiciel') && !g.tags.includes('Démo');
const opts = (o = {}) => ({ isGame, skip: [], uninstalled: false, tag: '', ...o });
const first = () => 0;

// unplayed first; barely played counts, played a lot does not
let r = choose([G('big', { playtimeMin: 900, lastPlayed: 5 }), G('new'), G('few', { playtimeMin: 20, lastPlayed: 9 })], opts(), new Set(), first);
assert.equal(r.game.id, 'new'); assert.equal(r.why, 'new');
r = choose([G('big', { playtimeMin: 900, lastPlayed: 5 }), G('few', { playtimeMin: 20, lastPlayed: 9 })], opts(), new Set(), first);
assert.equal(r.game.id, 'few'); assert.equal(r.why, 'barely');

// never the same one until all were seen, then it starts over
const lib = [G('a'), G('b'), G('c')];
let seen = new Set(); const got = [];
for (let i = 0; i < 3; i++) { r = choose(lib, opts(), seen, () => 0.99); got.push(r.game.id); seen = r.seen; assert.equal(r.wrapped, false); }
assert.deepEqual([...got].sort(), ['a', 'b', 'c']);
const lastSeen = [...seen].pop();
r = choose(lib, opts(), seen, first); assert.equal(r.wrapped, true); assert.equal(r.seen.size, 1);
assert.notEqual(r.game.id, lastSeen, 'starting over never repeats the game just shown');
assert.equal(choose([G('solo')], opts(), new Set(['solo']), first).game.id, 'solo');

// installed first; not installed only when asked, and only after the installed ones were seen
const mix = [G('off', { installed: false }), G('on')];
assert.equal(choose(mix, opts(), new Set(), first).game.id, 'on');
assert.equal(choose([G('off', { installed: false })], opts(), new Set(), first).empty, 'none');
assert.equal(choose(mix, opts({ uninstalled: true }), new Set(), first).game.id, 'on');
assert.equal(choose(mix, opts({ uninstalled: true }), new Set(['on']), first).game.id, 'off');

// nothing unplayed: the games left alone for the longest
r = choose([G('recent', { playtimeMin: 500, lastPlayed: 900 }), G('old', { playtimeMin: 500, lastPlayed: 100 })], opts(), new Set(), first);
assert.equal(r.game.id, 'old'); assert.equal(r.why, 'neglected');

// not this one: ruled out games never come back, and the empty cases say why
assert.deepEqual(eligible(lib, opts({ skip: ['a'] })).map((g) => g.id), ['b', 'c']);
assert.equal(choose(lib, opts({ skip: ['a', 'b', 'c'] }), new Set(), first).empty, 'skipped');
assert.equal(choose([], opts(), new Set(), first).empty, 'none');

// apps and demos are never suggested; genre filter from existing tags only
assert.equal(choose([G('app', { tags: ['Logiciel'] })], opts(), new Set(), first).empty, 'none');
const tagged = [G('x', { tags: ['Survie', 'Solo'] }), G('y', { tags: ['Survie'] }), G('z', { tags: ['Puzzle'] })];
assert.deepEqual(genres(tagged, opts()), ['Survie']);
assert.equal(choose(tagged, opts({ tag: 'Puzzle' }), new Set(), first).game.id, 'z');
console.log('pick OK');
