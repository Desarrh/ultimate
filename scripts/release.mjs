// Prépare une version publiable : build signé + latest.json pour la mise à jour automatique.
// Usage : node scripts/release.mjs <proprietaire/depot> <notes.md | "notes de version">
// CARGO_TARGET_DIR : dossier de compilation (src-tauri/target par défaut).
// Clé privée : %USERPROFILE%\.tauri\ultimate.key (jamais dans le dépôt).
import { execSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const repo = process.argv[2];
if (!repo || !repo.includes('/')) { console.error('Usage : node scripts/release.mjs proprietaire/depot ["notes"]'); process.exit(1); }
const notes = (fs.existsSync(process.argv[3] || '') ? fs.readFileSync(process.argv[3], 'utf8') : process.argv[3] || '').trim();
const target = process.env.CARGO_TARGET_DIR || 'src-tauri/target';
if (!notes) { console.error('Notes de version manquantes : elles s\'affichent dans la mise à jour.'); process.exit(1); }
const conf = JSON.parse(fs.readFileSync('src-tauri/tauri.conf.json', 'utf8'));
const v = conf.version;
const keyPath = path.join(os.homedir(), '.tauri', 'ultimate.key');
const env = { ...process.env, TAURI_SIGNING_PRIVATE_KEY: fs.readFileSync(keyPath, 'utf8'), TAURI_SIGNING_PRIVATE_KEY_PASSWORD: process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ?? '' };
// Rust écrit le chemin des sources dans l'exe : sans cela, le nom du compte Windows serait public.
env.CARGO_ENCODED_RUSTFLAGS = [[os.homedir(), '~'], [process.cwd(), '.']].map(([from, to]) => `--remap-path-prefix=${from}=${to}`).join('\x1f');
execSync('npx tauri build', { stdio: 'inherit', env, windowsHide: true });

const dir = path.join(target, 'release/bundle/nsis');
const setup = fs.readdirSync(dir).find((f) => f.endsWith(`_${v}_x64-setup.exe`));
if (!setup) throw new Error(`installeur ${v} introuvable dans ${dir}`);
const sig = fs.readFileSync(path.join(dir, `${setup}.sig`), 'utf8').trim();
const latest = {
  version: v,
  notes,
  pub_date: new Date().toISOString(),
  platforms: { 'windows-x86_64': { signature: sig, url: `https://github.com/${repo}/releases/download/v${v}/${encodeURIComponent(setup)}` } },
};
fs.writeFileSync(path.join(dir, 'latest.json'), JSON.stringify(latest, null, 2));
// Fixed names for the direct links of the README (releases/latest/download/…): they must be in every release.
const out = path.join(dir, `v${v}`);
fs.mkdirSync(out, { recursive: true });
const exe = path.join(target, 'release/Ultimate.exe');
const assets = {
  [setup]: path.join(dir, setup), [`${setup}.sig`]: path.join(dir, `${setup}.sig`), 'latest.json': path.join(dir, 'latest.json'),
  [`Ultimate_${v}_x64-portable.exe`]: exe, 'Ultimate-setup.exe': path.join(dir, setup), 'Ultimate-portable.exe': exe,
};
const who = path.basename(os.homedir()).toLowerCase(), bin = fs.readFileSync(exe);
if (bin.toString('latin1').toLowerCase().includes(`\\users\\${who}`)) throw new Error('le nom du compte Windows est dans l\'exe');
for (const [name, from] of Object.entries(assets)) fs.copyFileSync(from, path.join(out, name));
const sums = Object.keys(assets).filter((n) => n.endsWith('.exe')).map((n) => `${createHash('sha256').update(fs.readFileSync(path.join(out, n))).digest('hex')}  ${n}`);
fs.writeFileSync(path.join(out, 'SHA256SUMS'), sums.join('\n') + '\n');
console.log(`\nVersion ${v} prête. Publier tous les fichiers de ${out} sur https://github.com/${repo}/releases/new (tag v${v}).`);
console.log(`Source à mettre dans Ultimate > Paramètres : https://github.com/${repo}/releases/latest/download/latest.json`);
