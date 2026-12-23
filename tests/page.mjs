// The real page (a vite build) in a Chromium without any window, with an invented library: Rust is replaced by
// answers written in the test, and the network is cut. Used by interface.mjs.
import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import puppeteer from 'puppeteer-core';

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2', '.jpg': 'image/jpeg', '.png': 'image/png' };

/** chrome-headless-shell of Playwright (npx playwright install chromium), or CHROME_SHELL. */
export function browser() {
  if (process.env.CHROME_SHELL) return process.env.CHROME_SHELL;
  const root = path.join(process.env.LOCALAPPDATA || os.homedir(), 'ms-playwright');
  const l = fs.existsSync(root) ? fs.readdirSync(root).filter((d) => d.startsWith('chromium_headless_shell-')).sort() : [];
  return l.length ? path.join(root, l.at(-1), 'chrome-headless-shell-win64', 'chrome-headless-shell.exe') : null;
}

export const game = (o) => ({ source: 'steam', name: o.id, steamAppid: null, launch: `demo://${o.id}`, installPath: 'D:\\Jeux\\X', playtimeMin: 0, lastPlayed: 0, size: 1e9, cover: null, hero: null, logo: null, accent: null, deep: null, tags: ['RPG'], enriched: true, metaV: 5, installed: true, trackedMin: 0, update: false, recentMin: 0, ...o });
export const user = (o) => ({ collections: [], favorites: [], hidden: [], closeToTray: true, autostart: false, notify: true, autoBackup: true, backupDir: null, ratings: {}, lang: 'fr', gameMode: true, devGuard: true, adminGames: {}, tuning: {}, pickSkip: [], pickUninstalled: false, closeInGame: true, status: {}, views: [], prefCopies: [], splitCopies: [], queue: [], weekHours: null, ...o });

/**
 * `rust`: { command: 'body of a function (args, d)' } over the default answers; `d`: { lib, user, memos, … }.
 * Returns the page, with .calls(name), .open(id), .click(selector), .end().
 */
export async function page(dist, d, { rust = {}, width = 1440, height = 900, lang = 'fr', prefs } = {}) {
  d = { memos: {}, achsum: {}, hltb: {}, log: { days: {}, since: {} }, user: user(), ...d };
  const pic = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64');
  const srv = http.createServer((q, r) => {
    if (/^img\./.test(q.headers.host)) { r.writeHead(200, { 'Content-Type': 'image/png' }); r.end(pic); return; }
    const f = path.join(dist, new URL(q.url, 'http://x').pathname.replace(/^\/$/, '/index.html'));
    fs.readFile(f, (e, b) => { r.writeHead(e ? 404 : 200, { 'Content-Type': TYPES[path.extname(f)] || 'text/plain' }); r.end(e ? '' : b); });
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  const b = await puppeteer.launch({ executablePath: browser(), headless: 'shell', defaultViewport: { width, height }, args: [`--host-resolver-rules=MAP * 127.0.0.1:${srv.address().port}`, '--no-first-run', '--mute-audio'] });
  const p = (await b.pages())[0];
  p.errors = [];
  p.on('pageerror', (e) => p.errors.push(e.message));
  await p.evaluateOnNewDocument((d, rust, lang, prefs) => {
    window.__SYS_LANG__ = lang;
    if (prefs) localStorage.setItem('prefs', JSON.stringify(prefs));
    const log = window.__log = [], cbs = {}, on = {};
    let n = 0;
    const R = {
      get_cached: () => d.lib, get_memos: () => d.memos, get_achsum: () => d.achsum, get_user: () => d.user, get_hltb: () => d.hltb, get_activity: () => d.log,
      boot_info: () => ({ reopened: false, scan: false }), set_user: (a) => { d.user = a.u; }, socle_read: () => null, get_wallpaper: () => null, image_accent: () => null,
      take_cli: () => [], vigie_status: () => ({ found: false, path: null, caps: {} }), accounts_status: () => ({ steamKey: true, steamId: '1', epic: null }), refresh: () => 0,
      sync_achievements: () => null, friends: () => [], wishlist: () => [], free_games: () => [], steam_free_games: () => [], gog_free_games: () => [], app_version: () => '0', check_update: () => null,
      news: () => [], achievements: () => ({ unlocked: 0, total: 0, list: [], note: 'Aucun', ok: false }), screenshots: () => [], hltb: () => null, hw_info: () => ({ gpus: [], width: 1920, height: 1080, hz: 60 }),
      game_settings: () => null, set_memo: (a) => { d.memos[a.id] = a.text; }, launch: () => null, steam_search: () => [],
    };
    for (const [k, v] of Object.entries(rust)) R[k] = new Function('a', 'd', v);
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
    window.__TAURI_INTERNALS__ = {
      d,
      metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
      transformCallback: (cb) => { cbs[++n] = cb; return n; }, unregisterCallback() {}, convertFileSrc: (x) => 'http://asset.localhost/' + encodeURIComponent(x),
      invoke: async (c, a) => {
        log.push([c, a]);
        if (c === 'plugin:event|listen') { (on[a.event] ||= []).push(a.handler); return 1; }
        if (c.startsWith('plugin:')) return null;
        if (!R[c]) throw `unknown command ${c}`;
        return structuredClone(await R[c](a, d));
      },
    };
    window.__emit = (event, payload) => (on[event] || []).forEach((h) => cbs[h]({ event, payload, id: 1 }));
  }, d, rust, lang, prefs);
  p.calls = (name) => p.evaluate((x) => window.__log.filter((l) => l[0] === x).map((l) => l[1] ?? null), name);
  p.click = async (sel, ms = 250) => { if (!await p.evaluate((s) => { const e = document.querySelector(s); e?.click(); return !!e; }, sel)) throw new Error(`not found: ${sel}`); await sleep(ms); };
  p.open = async (id) => { await p.evaluate((i) => { const e = document.createElement('button'); e.dataset.act = 'sel'; e.dataset.id = i; document.body.append(e); e.click(); e.remove(); }, id); await sleep(400); };
  p.text = (sel) => p.evaluate((s) => document.querySelector(s)?.innerText.trim(), sel);
  p.end = async () => { await b.close(); srv.close(); };
  await p.goto('http://tauri.localhost/', { waitUntil: 'load' });
  return p;
}
