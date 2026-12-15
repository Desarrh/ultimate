// Thème partagé entre les applis (format du socle, MIGRATION §29) : ce fichier ne fait que traduire
// le thème reçu en variables CSS pour Ultimate. Pur : pas de DOM, testé par tests/shared.mjs.

// Couleurs de base du socle (theme::palette), et ses gris neutres (palette_base si aspect.neutre).
const BASE = {
  dark: { bg: 0x0F1B2D, surface: 0x13223A, text: 0xE7ECF4, muted: 0x9FB0C8, accent: 0x6FA8FF },
  light: { bg: 0xEFE6D3, surface: 0xF5EDDC, text: 0x2A2620, muted: 0x625846, accent: 0x2E5E9E },
};
const NEUTRAL = {
  dark: { bg: 0x111317, surface: 0x1A1D23, text: 0xECEEF2, muted: 0xA5ABB6 },
  light: { bg: 0xF2F3F5, surface: 0xFAFAFB, text: 0x1C1F24, muted: 0x596170 },
};
const rgb = (n) => [(n >> 16) & 255, (n >> 8) & 255, n & 255];
const hex = (n) => '#' + (n & 0xFFFFFF).toString(16).padStart(6, '0');
const lin = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; };
const lum = (n) => { const [r, g, b] = rgb(n); return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b); };
const contrast = (a, b) => { const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05); };
const mix = (a, b, t) => { const [p, q] = [rgb(a), rgb(b)]; return (p.map((v, i) => Math.round(v + (q[i] - v) * t)) .reduce((s, v) => (s << 8) | v, 0)); };
const clamp = (v, lo, hi, d) => (typeof v === 'number' && isFinite(v) ? Math.min(hi, Math.max(lo, v)) : d);

/** Le thème est-il sombre ? `sys` : Windows est en sombre. */
export function isDark(t, sys) {
  if (t.theme === 'sombre') return true;
  if (t.theme === 'clair') return false;
  if (t.theme === 'perso' && t.couleurs) return lum(t.couleurs.principale) < 0.35;
  return !!sys;
}

function palette(t, dark) {
  const k = dark ? 'dark' : 'light';
  const p = { ...BASE[k] };
  if (t.theme === 'perso' && t.couleurs) {
    p.bg = t.couleurs.principale; p.surface = t.couleurs.secondaire;
    const fg = [0xFFFFFF, 0x14141A].sort((a, b) => Math.min(contrast(b, p.bg), contrast(b, p.surface)) - Math.min(contrast(a, p.bg), contrast(a, p.surface)))[0];
    p.text = fg; p.muted = mix(fg, p.bg, 0.35);
  } else if (t.aspect?.neutre) Object.assign(p, NEUTRAL[k]);
  return p;
}

function accentOf(t, p, dark, image) {
  const a = t.accent, asp = t.aspect || {};
  const pick = (pair) => (Array.isArray(pair) ? pair[dark ? 0 : 1] : undefined);
  if (a && typeof a === 'object' && typeof a.perso === 'number') return a.perso;
  if (a === 'image') {
    const ai = asp.accent_image;
    if (Array.isArray(ai) && image && String(ai[0]).toLowerCase() === String(image).toLowerCase()) return ai[1];
    return pick(asp.accent) ?? p.accent;
  }
  return pick(asp.accent) ?? p.accent; // « appli » : l'accent de l'appli qui a envoyé le thème
}

/**
 * Traduit un thème partagé en réglages pour Ultimate.
 * @param t le champ `theme` du fichier ; @param o `{ sys, image }` : Windows en sombre, chemin de l'image de fond s'il est ouvert
 * Ce qui n'a pas d'équivalent dans Ultimate (densité, profil Nuit, fonds par vue, vitre du fond Windows…) est ignoré.
 */
export function resolve(t, o = {}) {
  t = t || {};
  const dark = isDark(t, o.sys), p = palette(t, dark);
  const accent = accentOf(t, p, dark, o.image);
  const f = t.fond && typeof t.fond === 'object' ? t.fond : null; // null : thème d'avant la v0.7.2 : on garde le fond d'Ultimate
  const src = f?.source?.type;
  const exact = !!f?.exact;
  const verre = clamp(f?.verre, 0, 1, 0.55);
  const fl = clamp(f?.flou_verre, 0, 1, 0.28);
  const ink = dark ? [255, 255, 255] : rgb(p.text);
  const vars = {
    '--d': hex(p.bg), '--bgrgb': rgb(p.bg).join(','), '--a': hex(accent),
    '--on-a': contrast(0x0A0A0C, accent) >= contrast(0xFFFFFF, accent) ? '#0A0A0C' : '#FFFFFF',
    '--fg': hex(p.text), '--muted': hex(p.muted), '--muted2': hex(mix(p.muted, p.bg, 0.3)),
    '--ink': ink.join(','), '--paper': rgb(p.surface).join(','), '--shade': dark ? '0,0,0' : '255,255,255',
    '--rk': String(clamp(t.arrondi, 0, 24, 12) / 12),
  };
  if (f) {
    vars['--ga'] = String(exact ? verre : Math.max(verre, 0.5));
    vars['--sa'] = String(exact ? verre : Math.max(verre, 0.94));
    vars['--gb'] = `${Math.round(fl * 40)}px`; vars['--sb'] = `${Math.round(fl * 40)}px`;
  }
  // fond : seuls « uni » et « image » existent dans Ultimate ; les autres sources laissent son fond
  const bg = f && (src === 'uni' || (src === 'image' && o.image))
    ? { image: src === 'image' ? o.image : null, blur: Math.round(clamp(f.flou, 0, 1, 0) * 64), dim: clamp(f.voile, 0, 1, 0),
        fit: f.cadrage === 'Ajuster' ? 'contain' : 'cover', pos: `${Math.round(clamp(f.ancre?.[0], 0, 1, 0.5) * 100)}% ${Math.round(clamp(f.ancre?.[1], 0, 1, 0.5) * 100)}%` }
    : null;
  return {
    dark, vars, bg, exact: !!bg && exact || (!!f && exact),
    font: typeof t.police === 'string' && t.police ? t.police : 'Segoe UI',
    zoom: clamp(t.taille_texte, 0.85, 1.3, 1), motion: t.animations !== false,
  };
}
