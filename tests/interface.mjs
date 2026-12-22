// What the page does with a mouse and a keyboard. Usage: node tests/interface.mjs [folder of a vite build]
import assert from 'node:assert/strict';
import { browser, game, page, sleep, user } from './page.mjs';

if (!browser()) { console.log('interface: skipped, no chrome-headless-shell'); process.exit(0); }
const DIST = process.argv[2] || 'dist';
const lib = () => [
  game({ id: 'steam:1', steamAppid: 1, name: 'Paper Kingdoms', playtimeMin: 300, lastPlayed: 1780000000 }),
  game({ id: 'pc:gone', source: 'pc', name: 'Tidewalker', launch: 'E:\\Jeux\\T\\t.exe', installed: false }),
];
const tests = {
  async 'typing in the memo survives the answers that come meanwhile'() {
    const late = (v, ms) => `return new Promise((r) => setTimeout(() => r(${v}), ${ms}))`;
    const p = await page(DIST, { lib: lib() }, { rust: { hltb: late('{ main: 10, plus: 12, full: 20, url: "https://x", name: "x" }', 900), news: late('[]', 1300) } });
    await sleep(500); await p.open('steam:1'); await p.click('.tab[data-v="memo"]', 450);
    await p.keyboard.type('abcdefghijklmnopqrstuvwxyz0123456789', { delay: 40 }); await sleep(100);
    assert.deepEqual(await p.evaluate(() => [document.querySelector('#memo-ta').value, document.activeElement.id]), ['abcdefghijklmnopqrstuvwxyz0123456789', 'memo-ta']);
    // out of the field, the page shows what came; the button under the mouse still answers
    const b = await p.$('[data-act="save-memo"]'); await b.click({ delay: 300 }); await sleep(600);
    assert.deepEqual(await p.calls('set_memo'), [{ id: 'steam:1', text: 'abcdefghijklmnopqrstuvwxyz0123456789' }]);
    assert.match(await p.text('#game'), /10 h/, 'the durations are there');
    return p;
  },
  async 'a double click on Play starts one game'() {
    const p = await page(DIST, { lib: lib() });
    await sleep(500); await p.open('steam:1');
    await (await p.$('.btns .play')).click({ count: 2 }); await sleep(500);
    assert.equal((await p.calls('launch')).length, 1);
    return p;
  },
  async 'a game whose exe is gone is looked for, not installed'() {
    const p = await page(DIST, { lib: lib() }, { rust: { move_custom: 'const g = d.lib.find((x) => x.id === a.id); g.installed = true; return g.launch = "F:\\\\t.exe";' } });
    await sleep(500); await p.open('pc:gone');
    assert.match(await p.text('.kicker'), /INTROUVABLE/); assert.equal(await p.text('.btns .play'), 'Retrouver…');
    await p.click('.btns .play', 500);
    assert.equal((await p.calls('launch')).length, 0); assert.equal(await p.text('.btns .play'), 'Jouer');
    return p;
  },
  async 'a game added during a scan shows at once'() {
    const added = JSON.stringify(game({ id: 'pc:new', source: 'pc', name: 'Neon Harvest' }));
    const p = await page(DIST, { lib: lib() }, { rust: { add_custom: `d.lib.push(${added}); return "pc:new"`, refresh: 'return new Promise(() => {})' } });
    await sleep(500); await p.click('[data-act="addgame"]', 600);
    assert.equal(await p.evaluate(() => document.querySelector('#eg-name')?.value), 'Neon Harvest');
    assert(await p.evaluate(() => /Neon Harvest/.test(document.querySelector('#home').innerHTML)));
    return p;
  },
  async 'settings held by another program are waited for, never replaced by empty ones'() {
    const p = await page(DIST, { lib: lib(), user: user({ favorites: ['steam:1'] }) }, { rust: { get_user: 'window.__n = (window.__n || 0) + 1; if (window.__n < 3) throw "user.json"; return d.user' } });
    await sleep(1200); assert.deepEqual(await p.calls('set_user'), []);
    await p.waitForFunction(() => document.querySelector('.home-head'), { timeout: 8000 }); await p.open('steam:1'); await p.click('[data-act="fav"]');
    assert.deepEqual((await p.calls('set_user')).at(-1)?.u.favorites, [], 'it knew the favourite');
    return p;
  },
  async 'a WebP picture becomes the background'() {
    const p = await page(DIST, { lib: lib() }, { prefs: { wp: 'file' }, rust: { set_wallpaper: 'return null' } });
    await sleep(500); await p.click('[data-act="settings"]', 500);
    await p.evaluate(async () => {
      const c = new OffscreenCanvas(8, 8); c.getContext('2d').fillRect(0, 0, 8, 8);
      const f = new File([await c.convertToBlob({ type: 'image/webp' })], 'x.webp', { type: 'image/webp' }), t = new DataTransfer();
      t.items.add(f); const i = document.querySelector('#wp-file'); i.files = t.files; i.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await sleep(700);
    assert.match((await p.calls('set_wallpaper'))[0].dataUrl, /^data:image\/jpeg;base64,/);
    return p;
  },
  async 'no answer from Steam is not zero achievements'() {
    const p = await page(DIST, { lib: lib(), achsum: { 'steam:1': [18, 30] } }, { rust: { achievements: 'return { unlocked: 0, total: 30, ok: false, note: "Steam ne répond pas", list: [{ name: "A", desc: "", icon: "", unlocked: false, unlockTime: 0, rarity: null }] }' } });
    await sleep(500); await p.open('steam:1');
    const t = await p.text('#game'); assert.match(t, /18 \/ 30/); assert.match(t, /Steam ne répond pas/); assert.doesNotMatch(t, /0 \/ 30/);
    return p;
  },
};
const only = process.argv[3];
let bad = 0;
await Promise.all([0, 1].map(async (k) => {
  for (const [name, f] of Object.entries(tests).filter(([n], i) => i % 2 === k && (!only || n.includes(only)))) {
    try { const p = await f(); assert.deepEqual(p.errors, []); await p.end(); console.log('ok  ', name); } catch (e) { bad++; console.log('FAIL', name, '\n    ', String(e.message).split('\n').slice(0, 6).join('\n     ')); }
  }
}));
console.log(bad ? `interface: ${bad} failed` : 'interface ok');
process.exit(bad ? 1 : 0);
