import assert from 'node:assert';
import { groupCopies, sameName } from '../src/copies.js';
const g = (id, name, steamAppid, o = {}) => ({ id, source: id.split(':')[0], name, steamAppid, installed: false, playtimeMin: 0, lastPlayed: 0, tags: [], ...o });
assert.equal(sameName('Café™: Night-Shift'), 'cafenightshift');
const lib = [
  g('steam:1', 'Ember Hollow', 1, { playtimeMin: 100, lastPlayed: 5 }), g('epic:a', 'EMBER HOLLOW®', 1, { installed: true, playtimeMin: 20, lastPlayed: 9 }),
  g('steam:2', 'Tidewalker', 2), g('epic:b', 'Tidewalker: Deluxe Edition', 2), // another edition: doubtful
  g('steam:3', 'Grim Rally', 3), g('gog:c', 'Grim Rally', 4), // another Steam page (remake): doubtful
  g('steam:5', 'Neon Harvest', 5), g('epic:d', 'Neon Harvest', null), // page unknown: doubtful
  g('epic:e', 'Velvet', 6), g('epic:f', 'Velvet', 6), g('gog:g', 'Velvet', 6), // twice on one store: doubtful
  g('steam:7', 'Quiet', 7), g('pc:h', 'Quiet', 7), // added by hand: on purpose
  g('steam:8', 'Orbit 2', 8), g('epic:i', 'Orbit', 8),
];
const out = groupCopies(lib);
assert.equal(out.length, lib.length - 1);
const m = out.find((x) => x.copies);
assert.deepEqual([m.id, m.playtimeMin, m.lastPlayed, m.installed, m.copies.map((c) => c.id)], ['epic:a', 120, 9, true, ['epic:a', 'steam:1']]);
assert.equal(groupCopies(lib, { pref: ['steam:1'] }).find((x) => x.copies).id, 'steam:1');
assert.equal(groupCopies(lib, { skip: (x) => x.id === 'epic:a' }), lib, 'a hidden copy is left alone');
console.log('copies ok');
