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
  async 'a small window draws what it shows, and nothing polls an absent controller'() {
    const many = Array.from({ length: 300 }, (_, i) => game({ id: `steam:${i + 10}`, steamAppid: i + 10, name: `Jeu ${i}`, playtimeMin: 300 - i, lastPlayed: 1780000000 - i }));
    const p = await page(DIST, { lib: many, user: user({ queue: many.slice(0, 5).map((g) => g.id) }) }, { width: 960, height: 620 });
    await sleep(900);
    assert(await p.evaluate(() => document.querySelectorAll('.cov').length) < 40);
    await p.evaluate(() => scrollTo(0, 1e6)); await sleep(400);
    assert(await p.evaluate(() => document.querySelectorAll('.cov').length) > 5, 'and draws the rest when it comes');
    assert.equal(await p.evaluate(async () => { let n = 0; navigator.getGamepads = () => { n++; return []; }; await new Promise((r) => setTimeout(r, 500)); return n; }), 0);
    return p;
  },
  async 'one game that changes is enough to update the page'() {
    const p = await page(DIST, { lib: lib() });
    await sleep(600);
    await p.evaluate(() => { const g = structuredClone(window.__TAURI_INTERNALS__.d.lib[0]); g.name = 'Quiet Orchard'; g.lastPlayed = 1790000000; window.__emit('games', [g]); });
    await sleep(1300);
    const t = await p.text('#home'); assert.match(t, /Quiet Orchard/); assert.match(t, /Tidewalker/); assert.doesNotMatch(t, /Paper Kingdoms/);
    return p;
  },
  async 'right click on a game: status, collection, hide and undo'() {
    const cols = Array.from({ length: 30 }, (_, i) => ({ name: `Collection ${i}`, color: '#5B9DFF', ids: [] }));
    const p = await page(DIST, { lib: lib(), user: user({ collections: cols }) }, { width: 960, height: 620 });
    await sleep(600); await p.evaluate(() => document.querySelector('.cov').scrollIntoView({ block: 'end', behavior: 'instant' })); await sleep(300);
    const at = await p.evaluate(() => { const r = [...document.querySelectorAll('.cov')].at(-1).getBoundingClientRect(); return [r.right - 6, r.bottom - 30]; });
    const inside = () => p.evaluate(() => [...document.querySelectorAll('#ctx .menu')].every((m) => { const r = m.getBoundingClientRect(); return r.left >= 0 && r.top >= 0 && r.right <= innerWidth && r.bottom <= innerHeight && m.scrollHeight <= m.clientHeight + 1; }));
    await p.mouse.click(...at, { button: 'right' }); await sleep(200);
    assert(await p.$('#ctx .menu')); assert(await inside());
    await p.click('#ctx [data-v="cols"]'); assert(await inside(), 'thirty collections, no scroll bar');
    await p.click('#ctx [data-act="togcol"][data-v="Collection 7"]'); assert(await p.$('#ctx .submenu'), 'several can be ticked');
    await p.click('#ctx [data-v="st"]'); assert(await inside()); await p.click('#ctx [data-act="status"][data-v="done"]');
    assert.equal(await p.$('#ctx .menu'), null);
    let u = (await p.calls('set_user')).at(-1).u; const id = u.collections[7].ids[0]; assert(id); assert.equal(u.status[id].s, 'done');
    const n = () => p.evaluate(() => document.querySelectorAll('.cov').length), before = await n();
    await p.mouse.click(...at, { button: 'right' }); await sleep(200); await p.click('#ctx [data-act="hide"]'); assert.equal(await n(), before - 1);
    await p.click('#toast [data-act="undo"]'); assert.equal(await n(), before);
    await p.mouse.click(...at, { button: 'right' }); await sleep(200); await p.keyboard.press('Escape'); await sleep(100); assert.equal(await p.$('#ctx .menu'), null);
    return p;
  },
  async 'a collection is renamed with its views, deleted, and comes back'() {
    const p = await page(DIST, { lib: lib(), user: user({ collections: [{ name: 'Soir', color: '#5B9DFF', ids: ['steam:1'] }], views: [{ name: 'V', col: 'c:Soir', st: '', src: 'all', sort: 'recent', dir: 'desc', layout: 'grid' }] }) });
    await sleep(600); await p.click('.col[data-v="c:Soir"]'); await p.click('[data-act="editcol"]', 400);
    await p.keyboard.type('Dimanche'); await p.keyboard.press('Enter'); await sleep(300);
    let u = (await p.calls('set_user')).at(-1).u; assert.deepEqual([u.collections[0].name, u.collections[0].ids, u.views[0].col], ['Dimanche', ['steam:1'], 'c:Dimanche']);
    assert.match(await p.text('#lib h2'), /Dimanche/);
    await p.click('[data-act="editcol"]', 300); await p.click('[data-act="delcol"]');
    assert.equal((await p.calls('set_user')).at(-1).u.collections.length, 0);
    await p.click('#toast [data-act="undo"]'); u = (await p.calls('set_user')).at(-1).u; assert.deepEqual([u.collections[0].name, u.collections[0].ids], ['Dimanche', ['steam:1']]);
    return p;
  },
  async 'a backup is chosen by its date, and asked before it is put back'() {
    const p = await page(DIST, { lib: lib() }, { rust: { list_saves: 'return [{ at: 1797000000, files: 3, size: 1200000, whole: true }, { at: 1796000000, files: 2, size: 900, whole: false }]', restore_save: 'return [3, 3]' } });
    await sleep(500); await p.open('steam:1'); await p.click('[data-menu="opts"]'); await p.click('[data-act="saves"]', 400);
    assert.match(await p.text('#modal'), /3 fichier.*1,2 Mo[\s\S]*incomplète/);
    await p.click('[data-act="save-back"][data-v="1797000000"]'); assert.deepEqual(await p.calls('restore_save'), []);
    await p.click('[data-act="confirm-yes"]', 400);
    assert.deepEqual(await p.calls('restore_save'), [{ id: 'steam:1', at: 1797000000 }]); assert.match(await p.text('#toast'), /Restauré : 3/);
    return p;
  },
  async 'a picture of the user becomes the cover, and the first one comes back'() {
    const l = lib(); l[0].cover = 'https://x/first.jpg';
    const p = await page(DIST, { lib: l }, { rust: { set_cover: 'return a.dataUrl ? "D:\\\\c\\\\mine.jpg" : null' } });
    await sleep(500); await p.open('steam:1'); await p.click('[data-menu="opts"]'); await p.click('[data-v="manage"]');
    const [ch] = await Promise.all([p.waitForFileChooser(), p.evaluate(() => document.querySelector('[data-act="cover"]').click())]);
    await ch.accept(['assets/icon.png']); await sleep(700);
    assert.match((await p.calls('set_cover'))[0].dataUrl, /^data:image\/jpeg;base64,/);
    const art = async () => { await p.click('#back', 500); return p.evaluate(() => document.querySelector('.cov[data-id="steam:1"] img')?.getAttribute('src') || ''); };
    assert.match(decodeURIComponent(await art()), /mine\.jpg/);
    await p.open('steam:1'); await p.click('[data-menu="opts"]'); await p.click('[data-v="manage"]'); await p.click('[data-act="cover-del"]', 400);
    assert.match(decodeURIComponent(await art()), /first\.jpg/);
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
