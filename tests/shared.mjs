import { resolve, isDark } from '../src/shared.js';
import assert from 'node:assert/strict';

const sample = { fond: { source: { type: 'image', chemin: 'C:\\Dev\\maquettes\\socle-072\\image-essai.jpg' }, flou: 0, voile: 0, verre: 0.65, exact: true, flou_verre: 0.17, cadrage: 'Remplir', ancre: [0.5, 0.4] },
  accent: 'image', theme: 'sombre', animations: true, police: 'Arial', taille_texte: 1, densite: 'normale', arrondi: 12, couleurs: { principale: 1779234, secondaire: 2372397 },
  aspect: { neutre: false, verre: null, accent: [4114101, 1012582], accent_image: ['C:\\Dev\\maquettes\\socle-072\\image-essai.jpg', 7520970] } };
const r = resolve(sample, { sys: false, image: 'C:\\Dev\\maquettes\\socle-072\\image-essai.jpg' });
assert.equal(r.dark, true); assert.equal(r.exact, true);
assert.equal(r.vars['--ga'], '0.65'); assert.equal(r.vars['--sa'], '0.65'); // exact: held as chosen
assert.equal(r.vars['--rk'], '1'); assert.equal(r.font, 'Arial'); assert.equal(r.bg.fit, 'cover'); assert.equal(r.bg.pos, '50% 40%');
assert.equal(r.vars['--a'], '#72c2ca'); // accent "image", same image as the one sent
assert.equal(resolve(sample, { image: 'D:\\autre.jpg' }).vars['--a'], '#3ec6b5'); // another image: the sender's own accent

assert.equal(resolve({ ...sample, fond: null }, {}).bg, null); // pre-0.7.2 file: Ultimate keeps its background
assert.ok(!('--ga' in resolve({ ...sample, fond: null }, {}).vars));
assert.equal(resolve({ ...sample, fond: { ...sample.fond, exact: false, verre: 0.1 } }, { image: 'x' }).vars['--ga'], '0.5'); // not exact: at least readable
assert.equal(resolve({ ...sample, fond: { ...sample.fond, exact: true, verre: 0 } }, { image: 'x' }).vars['--ga'], '0'); // down to transparent
assert.equal(resolve({ fond: { source: { type: 'spotlight' } } }, {}).bg, null); // no equivalent: own background stays
assert.equal(resolve({ fond: { source: { type: 'image', chemin: 'x' } } }, {}).bg, null); // image missing: own background stays
assert.equal(resolve({ fond: { source: { type: 'uni' } } }, {}).bg.image, null);

assert.equal(isDark({ theme: 'auto' }, true), true); assert.equal(isDark({ theme: 'auto' }, false), false);
const light = resolve({ theme: 'clair' }, {});
assert.equal(light.vars['--d'], '#efe6d3'); assert.equal(light.vars['--ink'], '42,38,32'); assert.equal(light.dark, false);
assert.equal(resolve({ theme: 'clair', aspect: { neutre: true } }, {}).vars['--d'], '#f2f3f5');
const perso = resolve({ theme: 'perso', couleurs: { principale: 0xFFFFFF, secondaire: 0xEEEEEE } }, {});
assert.equal(perso.dark, false); assert.equal(perso.vars['--fg'], '#14141a');
assert.equal(resolve({ theme: 'sombre', accent: { perso: 0xFF0000 } }, {}).vars['--on-a'], '#0A0A0C');
assert.equal(resolve({ arrondi: 0 }, {}).vars['--rk'], '0');
assert.equal(resolve({ taille_texte: 9 }, {}).zoom, 1.3);
assert.equal(resolve({ animations: false }, {}).motion, false);
console.log('shared.mjs OK');
