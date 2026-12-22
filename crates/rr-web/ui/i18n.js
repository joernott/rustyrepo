// Translations of the web UI. The key of a text is its English wording;
// a language is a catalog English → translation (i18n/<lang>.js). Missing
// entries fall back to English. `cargo test -p rr-web` checks that every
// text marked in app.js has an entry in every catalog, and no more.
//
//   T('Delete')                              a text
//   T('{n} more – refine the filter.', { n })  with values
//   Tn(n, '{n} package', '{n} packages')     singular and plural
//   N_('Dashboard')                          marks a text kept for later T(x)

import de from './i18n/de.js';

/** Languages of the UI: code, name in that language. */
export const LANGUAGES = [['en', 'English'], ['de', 'Deutsch']];
const CATALOGS = { de };

function initial() {
  let stored = null;
  try { stored = localStorage.getItem('rr-lang'); } catch { /* storage disabled */ }
  if (LANGUAGES.some(([c]) => c === stored)) return stored;
  for (const l of navigator.languages || [navigator.language || 'en']) {
    const c = String(l).toLowerCase().split('-')[0];
    if (LANGUAGES.some(([x]) => x === c)) return c;
  }
  return 'en';
}

let lang = initial();
document.documentElement.lang = lang;

export const language = () => lang;

/** Chooses the language (remembered in the browser); the caller re-renders. */
export function setLanguage(code) {
  lang = LANGUAGES.some(([c]) => c === code) ? code : 'en';
  document.documentElement.lang = lang;
  try { localStorage.setItem('rr-lang', lang); } catch { /* private mode */ }
}

const fill = (text, vars) => (vars ? text.replace(/\{(\w+)\}/g, (m, k) => (k in vars ? String(vars[k]) : m)) : text);

export function T(text, vars) {
  const cat = CATALOGS[lang];
  return fill((cat && cat[text]) || text, vars);
}

/** Singular or plural; the catalog key is "singular|plural". */
export function Tn(n, one, other, vars = {}) {
  const v = { n, ...vars };
  const cat = CATALOGS[lang];
  const tr = cat && cat[`${one}|${other}`];
  const [o, p] = tr ? tr.split('|') : [one, other];
  return fill(n === 1 ? o : p, v);
}

export const N_ = (text) => text;

/** The locale for dates and numbers. */
export const locale = () => (lang === 'de' ? 'de-DE' : undefined);
