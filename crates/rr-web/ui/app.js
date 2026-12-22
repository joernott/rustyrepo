// Rustyrepo web UI: a client of the REST API (/api/v1) using the session
// cookie and the CSRF token from /auth/me. Text reaches the DOM only through
// textContent, never as markup; the server's Content-Security-Policy forbids
// inline scripts and other origins.

import { render as renderMarkdown, headings as docHeadings, plain as plainMarkdown } from './markdown.js';
import { LANGUAGES, N_, T, Tn, language, locale, setLanguage } from './i18n.js';

const ROLES = ['viewer', 'operator', 'admin'];
const state = { me: null, timers: [], streams: [], reposCache: null, os: {}, remoteOs: {}, docs: {} };

// Words the server sends as values (job states and kinds, roles, changes of
// an apply): shown translated, sent back as they are.
const VALUE_LABELS = {
  queued: N_('queued'), running: N_('running'), succeeded: N_('succeeded'), warning: N_('warning'), failed: N_('failed'), cancelled: N_('cancelled'),
  sync: N_('sync'), upload: N_('upload'), remove: N_('remove'), gc: N_('gc'), verify: N_('verify'),
  viewer: N_('viewer'), operator: N_('operator'), admin: N_('admin'),
  create: N_('create'), update: N_('update'), delete: N_('delete'), unchanged: N_('unchanged'),
  remote: N_('remote'), repository: N_('repository'), 'signing-key': N_('signing key'), monitor: N_('monitor'), publication: N_('publication'),
};
const valueLabel = (v) => (Object.hasOwn(VALUE_LABELS, v) ? T(VALUE_LABELS[v]) : v);

// ------------------------------------------------------------ DOM helpers

function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2), v);
    else if (k === 'class') el.className = v;
    // The Content-Security-Policy forbids style attributes, not the style object.
    else if (k === 'style') el.style.cssText = v;
    else if (['value', 'checked', 'disabled', 'selected', 'multiple', 'required'].includes(k)) el[k] = v;
    else if (k === 'href') el.setAttribute('href', safeHref(v));
    else el.setAttribute(k, v === true ? '' : String(v));
  }
  append(el, children);
  return el;
}

function append(el, children) {
  for (const c of children.flat(Infinity)) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : String(c));
  }
  return el;
}
/** Like el.append / el.replaceChildren, but skips null, undefined and false. */
const add = (el, ...children) => append(el, children);
const fill = (el, ...children) => { el.replaceChildren(); return append(el, children); };

/** Only links into the UI or the API of this server. */
function safeHref(v) {
  const s = String(v);
  return s.startsWith('#') || (s.startsWith('/') && !s.startsWith('//')) ? s : '#/';
}

const enc = encodeURIComponent;
const link = (href, ...text) => h('a', { href }, ...text);
const repoLink = (name) => (name ? h('a', { href: `#/repositories/${enc(name)}`, class: 'named' }, osIcon(state.os[name]), name) : '–');

// Operating systems: id (file in assets/os), label, pattern for guessing
// from the names, upstream URLs and publication paths. The first match wins.
const OS = [
  ['almalinux', 'AlmaLinux', /alma/],
  ['rockylinux', 'Rocky Linux', /rocky/],
  ['centos', 'CentOS', /centos/],
  ['fedora', 'Fedora / EPEL', /fedora|epel/],
  ['redhat', 'Red Hat Enterprise Linux', /rhel|red-?hat|\bubi\d|\bel\d/],
  ['opensuse', 'openSUSE', /opensuse|\bleap\b|tumbleweed/],
  ['suse', 'SUSE Linux Enterprise', /suse|\bsles?\d*\b/],
  ['ubuntu', 'Ubuntu', /ubuntu|\b(focal|jammy|noble|plucky|questing)\b/],
  ['linuxmint', 'Linux Mint', /linuxmint|\bmint\b/],
  ['raspberrypi', 'Raspberry Pi OS', /raspbian|raspberrypi|raspios/],
  ['kalilinux', 'Kali Linux', /\bkali\b/],
  ['proxmox', 'Proxmox', /proxmox|\bpve\b/],
  ['debian', 'Debian', /debian|\b(buster|bullseye|bookworm|trixie|forky|sid)\b/],
  ['archlinux', 'Arch Linux', /archlinux|\barch\b/],
  ['alpinelinux', 'Alpine Linux', /alpine/],
  ['linux', N_('Linux (other)'), null],
];

/** The explicit choice, or a guess from the text; `generic` if nothing fits. */
function detectOs(explicit, text) {
  if (explicit) return OS.some(([id]) => id === explicit) ? explicit : 'generic';
  const t = text.toLowerCase();
  const hit = OS.find(([, , re]) => re && re.test(t));
  return hit ? hit[0] : 'generic';
}

function osIcon(id) {
  if (!id) return null;
  const known = OS.find(([x]) => x === id);
  return h('img', { class: 'os', src: `assets/os/${known ? id : 'generic'}.svg`, alt: '', 'aria-hidden': 'true', title: known ? T(known[1]) : T('Packages') });
}

// Chapters of the built-in documentation behind the "?" links: chapter,
// heading in it (optional). `cargo test -p rr-web` checks that each exists.
const HELP = {
  dashboard: ['admin-guide/07.Day-to-day-operations'],
  repositories: ['admin-guide/06.Remotes-repositories-and-signing-keys', 'repositoriesname'],
  repository: ['admin-guide/05.Configuration', 'sync'],
  repoEdit: ['admin-guide/06.Remotes-repositories-and-signing-keys', 'repositoriesname'],
  strategies: ['admin-guide/06.Remotes-repositories-and-signing-keys', 'strategies'],
  uploads: ['admin-guide/07.Day-to-day-operations', 'upload-and-remove-packages'],
  deps: ['admin-guide/07.Day-to-day-operations', 'dependency-closure'],
  remotes: ['admin-guide/06.Remotes-repositories-and-signing-keys', 'remotesname'],
  monitors: ['admin-guide/16.Release-monitors'],
  monitorEdit: ['admin-guide/16.Release-monitors', 'configuration'],
  remoteEdit: ['vendor-repositories/03.Defining-the-remote'],
  snapshot: ['admin-guide/07.Day-to-day-operations', 'snapshots'],
  publications: ['admin-guide/07.Day-to-day-operations', 'publish-promote-roll-back-unpublish'],
  jobs: ['admin-guide/07.Day-to-day-operations', 'jobs-and-logs'],
  keys: ['admin-guide/06.Remotes-repositories-and-signing-keys', 'signing-keys'],
  storage: ['admin-guide/07.Day-to-day-operations', 'garbage-collection'],
  access: ['auth/02.Roles'],
  tokens: ['auth/07.API-tokens'],
  account: ['auth/08.Web-UI-sessions'],
  audit: ['security/10.Audit-and-logs'],
  writeBack: ['admin-guide/06.Remotes-repositories-and-signing-keys', 'changes-made-in-the-web-ui-or-through-the-api'],
};

/** A small "?" that opens a chapter of the documentation in a new tab. */
function help(ref) {
  const [chapter, anchor] = ref;
  const label = (anchor || chapter.replace(/^.*\/\d+\./, '')).replace(/-/g, ' ');
  return h('a', { class: 'help', href: `#/docs/${chapter}${anchor ? `/${anchor}` : ''}`, target: '_blank', rel: 'noopener', title: T('Documentation'), 'aria-label': T('Documentation: {label}', { label }) }, '?');
}

/** The headline of a page: the pages above it, its name, the help link. */
function title(crumbs, text, ref) {
  return [h('h1', null, crumbs.map((c) => [c, h('span', { class: 'sep' }, ' / ')]), text), ref ? help(ref) : null];
}
const jobLink = (id) => link(`#/jobs/${id}`, `#${id}`);
const snapLink = (id) => (id ? link(`#/snapshots/${id}`, `#${id}`) : '–');
const badge = (text, cls = '') => h('span', { class: `badge ${cls}` }, text);
const stateBadge = (s) => h('span', { class: `badge state-${s}` }, valueLabel(s));
const panel = (title, ...body) => h('section', { class: 'panel' }, title ? h('h2', null, title) : null, ...body);
const msg = (kind, ...text) => h('div', { class: `msg ${kind}`, role: kind === 'error' ? 'alert' : 'status' }, ...text);
const empty = (text) => h('div', { class: 'empty' }, text);
const spacer = () => h('div', { class: 'spacer' });

function table(headers, rows, emptyText) {
  if (!rows.length) return empty(emptyText || T('Nothing here yet.'));
  return h('div', { class: 'table-wrap' }, h('table', null,
    h('thead', null, h('tr', null, headers.map((x) => {
      const [label, cls] = Array.isArray(x) ? x : [x];
      return h('th', { class: cls }, label);
    }))),
    h('tbody', null, rows)));
}

const td = (cls, ...c) => h('td', { class: cls }, ...c);
const kv = (pairs) => h('dl', { class: 'kv' }, pairs.filter(Boolean).map(([k, v]) => [h('dt', null, k), h('dd', null, v ?? '–')]));

let fieldIds = 0;
function field(label, input, hint, control) {
  if (!input.id) input.id = `f${++fieldIds}`;
  const hintEl = hint ? h('div', { class: 'hint', id: `${input.id}-hint` }, hint) : null;
  if (hintEl) input.setAttribute('aria-describedby', hintEl.id);
  return h('div', { class: 'field' }, h('label', { for: input.id }, label), control || input, hintEl);
}

const ARCHES = {
  rpm: ['x86_64', 'aarch64', 'noarch', 'i686', 'ppc64le', 's390x', 'riscv64', 'src'],
  deb: ['amd64', 'arm64', 'all', 'i386', 'armhf', 'armel', 'ppc64el', 's390x', 'riscv64'],
};

/**
 * Several values, each chosen from a list of suggestions or typed. Use as
 * `field(label, pick.input, hint, pick.el)`; `pick.values()` is the result.
 */
function multiPick(values, options) {
  const id = `f${++fieldIds}`;
  const list = h('datalist', { id: `${id}-list` });
  const chips = h('span', { class: 'chip-list' });
  const entry = input({ id, list: `${id}-list`, autocomplete: 'off', placeholder: T('choose or type') });
  let current = [...values];
  const pick = { input: entry, options };
  const draw = () => {
    fill(chips, current.map((v) => h('span', { class: 'chip' }, v, h('button', {
      type: 'button', 'aria-label': T('remove {v}', { v }), onclick: () => { current = current.filter((x) => x !== v); draw(); },
    }, '×'))));
    fill(list, pick.options.filter((o) => !current.includes(o)).map((o) => h('option', { value: o })));
  };
  const take = () => {
    const typed = words(entry.value);
    if (!typed.length) return;
    current = [...current, ...typed.filter((v) => !current.includes(v))];
    entry.value = '';
    draw();
  };
  entry.addEventListener('keydown', (ev) => {
    if ((ev.key === 'Enter' || ev.key === ',') && entry.value.trim()) { ev.preventDefault(); take(); }
    else if (ev.key === ',') ev.preventDefault();
    else if (ev.key === 'Backspace' && !entry.value && current.length) { current = current.slice(0, -1); draw(); }
  });
  // Picking a suggestion fills the field with exactly that value.
  entry.addEventListener('input', () => { if (pick.options.includes(entry.value)) take(); });
  entry.addEventListener('change', take);
  pick.el = h('div', { class: 'chips' }, chips, entry, list);
  pick.values = () => { take(); return current; };
  pick.setOptions = (o) => { pick.options = o; draw(); };
  draw();
  return pick;
}
const check = (label, input) => h('label', { class: 'check' }, input, h('span', null, label));
const input = (attrs) => h('input', { type: 'text', ...attrs });
function select(options, value, attrs = {}) {
  return h('select', attrs, options.map((o) => {
    const [v, label] = Array.isArray(o) ? o : [o, o];
    return h('option', { value: v, selected: v === value }, label);
  }));
}
const words = (s) => s.split(/[\s,]+/).map((x) => x.trim()).filter(Boolean);
const lines = (s) => s.split('\n').map((x) => x.trim()).filter(Boolean);

// ------------------------------------------------------------ field checks

/**
 * Checks a field when it is left: a mark right of it (in the fancy theme a
 * light) and the reason below it. `test(value)` returns '' (fine), a message
 * (wrong) or { ok: note } (fine, with a note); it may be async. Empty fields
 * are only wrong if required; disabled or hidden ones are not checked. Use as
 * field(label, el, hint, c.el); `c.run()` checks now and resolves to the
 * message or ''. `extra` goes between the field and the mark.
 */
function checked(el, test, ...extra) {
  const mark = h('span', { class: 'valid', 'aria-hidden': 'true' });
  const note = h('div', { class: 'check-note', 'aria-live': 'polite' });
  let seq = 0;
  const show = (st, text) => {
    mark.dataset.state = st;
    note.textContent = text || '';
    note.className = `check-note ${st}`;
    if (st === 'bad') el.setAttribute('aria-invalid', 'true'); else el.removeAttribute('aria-invalid');
  };
  const run = async () => {
    const n = ++seq;
    const v = el.value.trim();
    if (el.disabled || el.closest('[hidden]')) { show('', ''); return ''; }
    if (!v) {
      const r = el.required ? T('Required.') : '';
      show(r ? 'bad' : '', r);
      return r;
    }
    let r;
    try { r = await test(v); } catch (e) { r = e.message; }
    const bad = typeof r === 'string' ? r : '';
    if (n === seq) show(bad ? 'bad' : 'ok', bad || (r && r.ok) || '');
    return bad;
  };
  el.addEventListener(el.tagName === 'SELECT' ? 'change' : 'blur', run);
  el.addEventListener('input', () => { if (mark.dataset.state) show('', ''); });
  return { el: h('div', { class: 'checked' }, h('div', { class: 'checked-row' }, el, ...extra, mark), note), run, input: el };
}

/** Runs the checks of a form; focuses the first wrong field and throws. */
async function checkAll(list) {
  const results = await Promise.all(list.map((c) => c.run()));
  const i = results.findIndex(Boolean);
  if (i >= 0) {
    list[i].input.focus();
    throw new Error(T('Please correct the marked fields.'));
  }
}

const FIELD_CHECKS = {
  url(v) {
    try {
      const u = new URL(v);
      return /^https?:$/.test(u.protocol) && u.host ? '' : T('Needs an http or https address.');
    } catch { return T('Not a valid address.'); }
  },
  regex(v) {
    // The server uses Rust's syntax: (?P<name>…) is (?<name>…) in JavaScript.
    try { new RegExp(v.replace(/\(\?P</g, '(?<')); return ''; } catch (e) { return T('Not a valid regular expression: {error}', { error: e.message }); }
  },
  path: (v) => (v.startsWith('/') ? '' : T('Needs an absolute path on the server.')),
  async cron(v) {
    const r = await api('GET', `/schedule?cron=${enc(v)}`);
    return { ok: T('Next: {times}', { times: r.next.map((t) => fmt.time(Date.parse(t) / 1000)).join(', ') }) };
  },
};

/**
 * A field filled from others until "Custom" is ticked. `compute()` returns
 * the derived value, null if only an own value works (the field is open,
 * without the switch) or undefined if the field does not apply (empty and
 * closed). `value()` is the own value, '' while derived.
 */
function derived(el, compute, own) {
  const box = h('input', { type: 'checkbox', checked: !!own });
  const toggle = h('label', { class: 'check custom', title: T('Enter an own value instead of the derived one') }, box, h('span', null, T('Custom')));
  let mine = own ? el.value : '';
  const d = {
    toggle,
    sync() {
      const v = compute();
      const mode = v === undefined ? 'none' : v === null ? 'own' : 'derived';
      toggle.hidden = mode !== 'derived';
      if (mode === 'own' || (mode === 'derived' && box.checked)) {
        if (el.disabled) { el.disabled = false; el.value = mine; }
      } else {
        if (!el.disabled) mine = el.value;
        el.disabled = true;
        el.value = mode === 'none' ? '' : v;
      }
    },
    value: () => (el.disabled ? '' : el.value.trim()),
  };
  box.addEventListener('change', () => { d.sync(); if (box.checked) el.focus(); });
  return d;
}

/** A magnifying glass, drawn without markup strings. */
function searchIcon() {
  const ns = 'http://www.w3.org/2000/svg';
  const el = (tag, attrs) => {
    const e = document.createElementNS(ns, tag);
    for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
    return e;
  };
  const svg = el('svg', { viewBox: '0 0 24 24', width: '17', height: '17', fill: 'none', stroke: 'currentColor', 'stroke-width': '2.4', 'stroke-linecap': 'round', 'aria-hidden': 'true' });
  svg.append(el('circle', { cx: '10', cy: '10', r: '6.5' }), el('path', { d: 'M15 15l6 6' }));
  return svg;
}

/** A button with only an icon and a label for screen readers. */
const iconButton = (icon, label, onclick) => h('button', { type: 'button', class: 'icon-button', 'aria-label': label, title: label, onclick }, icon);

/** Lets the user pick a package of a repository; resolves to its name or undefined. */
function packageSearch(repo, initial) {
  return new Promise((resolve) => {
    const d = h('dialog', { 'aria-label': T('Search packages'), class: 'search-dialog' });
    const done = (v) => { d.close(); d.remove(); resolve(v); };
    const q = input({ value: initial || '', 'aria-label': T('Part of the name'), placeholder: T('Part of the name'), autocomplete: 'off' });
    const list = h('div', { class: 'search-results' });
    let seq = 0;
    let timer;
    const search = async () => {
      const n = ++seq;
      try {
        const r = await api('GET', `/repositories/${enc(repo)}/packages?q=${enc(q.value.trim())}&limit=100`);
        if (n !== seq) return;
        fill(list, table([T('Package'), T('Newest version')], r.map((p) => h('tr', null,
          td(null, h('a', { href: '#', onclick: (ev) => { ev.preventDefault(); done(p.name); } }, p.name)), td('mono small', p.version))),
        T('No packages match.')),
        r.length === 100 ? h('div', { class: 'muted small' }, T('Only the first 100 – refine the search.')) : null);
      } catch (e) { if (n === seq) fill(list, msg('error', e.message)); }
    };
    q.addEventListener('input', () => { clearTimeout(timer); timer = setTimeout(search, 200); });
    d.addEventListener('cancel', () => done(undefined));
    append(d, [h('h2', null, T('Packages in {repository}', { repository: repo })), q, list,
      h('div', { class: 'buttons' }, h('button', { type: 'button', onclick: () => done(undefined) }, T('Cancel')))]);
    document.body.append(d);
    d.showModal();
    search();
  });
}

/** YAML of plain data, for showing a configuration entry. */
function toYaml(v, ind = '') {
  const filled = (x) => x && typeof x === 'object' && (Array.isArray(x) ? x.length : Object.keys(x).length);
  if (Array.isArray(v)) {
    if (!v.length) return `${ind}[]`;
    return v.map((x) => `${ind}- ${toYaml(x, `${ind}  `).trimStart()}`).join('\n');
  }
  if (v && typeof v === 'object') {
    const keys = Object.keys(v).filter((k) => v[k] !== undefined);
    if (!keys.length) return `${ind}{}`;
    return keys.map((k) => (filled(v[k]) ? `${ind}${k}:\n${toYaml(v[k], `${ind}  `)}` : `${ind}${k}: ${toYaml(v[k])}`)).join('\n');
  }
  if (v === null || v === undefined) return `${ind}null`;
  if (typeof v !== 'string') return `${ind}${v}`;
  const plain = /^[A-Za-z0-9_/@][A-Za-z0-9_./@ -]*$/.test(v) && !/ $/.test(v)
    && !/^(true|false|null|yes|no|on|off|y|n|[-+]?[0-9][0-9._:e+-]*)$/i.test(v);
  return `${ind}${plain ? v : JSON.stringify(v)}`;
}

/** A copy without the secrets typed into a form. */
function redactSecrets(v) {
  if (Array.isArray(v)) return v.map(redactSecrets);
  if (v && typeof v === 'object') {
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k,
      /^(token|password|secret|private_key|passphrase)$/.test(k) && typeof x === 'string' ? '<redacted>' : redactSecrets(x)]));
  }
  return v;
}

// ------------------------------------------------------------- formatting

const fmt = {
  time(t) {
    if (!t) return '–';
    return new Date(t * 1000).toLocaleString(locale(), {
      year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit',
    });
  },
  ago(t) {
    if (!t) return T('never');
    const s = Math.round(Date.now() / 1000 - t);
    if (s < 0) return T('in {d}', { d: fmt.dur(-s) });
    if (s < 45) return T('just now');
    return T('{d} ago', { d: fmt.dur(s) });
  },
  dur(s) {
    if (s === null || s === undefined) return '–';
    s = Math.round(s);
    if (s < 60) return `${s} s`;
    if (s < 3600) return `${Math.round(s / 60)} min`;
    if (s < 86400) return `${num(s / 3600, 1)} h`;
    return `${num(s / 86400, 1)} ${T('d')}`;
  },
  bytes(n) {
    if (n === null || n === undefined) return '–';
    const u = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
    let i = 0;
    let v = Number(n);
    while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
    return i === 0 ? `${v} B` : `${num(v, 1, 1)} ${u[i]}`;
  },
};
/** A number in the language of the UI, with at most (at least) that many decimals. */
function num(v, max = 0, min = 0) {
  return Number(v).toLocaleString(locale(), { maximumFractionDigits: max, minimumFractionDigits: min });
}
const when = (t) => h('span', { title: fmt.time(t) }, fmt.ago(t));
const jobDuration = (j) => (j.started_at ? fmt.dur((j.finished_at || Date.now() / 1000) - j.started_at) : '–');

// -------------------------------------------------------------------- API

class ApiError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

async function api(method, path, body, opts = {}) {
  const headers = { accept: 'application/json' };
  if (method !== 'GET' && state.me && state.me.csrf) headers['x-csrf-token'] = state.me.csrf;
  let payload;
  if (body instanceof FormData) payload = body;
  else if (body !== undefined) {
    headers['content-type'] = 'application/json';
    payload = JSON.stringify(body);
  }
  const r = await fetch(`/api/v1${path}`, { method, headers, body: payload, credentials: 'same-origin', cache: 'no-store' });
  if (r.status === 401 && !opts.allow401) {
    state.me = null;
    go('#/login');
    throw new ApiError(401, T('Your session has ended. Please log in again.'));
  }
  const ct = r.headers.get('content-type') || '';
  const data = r.status === 204 ? null : ct.includes('json') ? await r.json() : await r.text();
  if (!r.ok) {
    let text = (data && data.error) || (typeof data === 'string' && data) || r.statusText;
    const retry = r.headers.get('retry-after');
    if (r.status === 429 && retry) text += ` ${T('(try again in {d})', { d: fmt.dur(Number(retry)) })}`;
    throw new ApiError(r.status, text);
  }
  return data;
}

const can = (role) => !!state.me && ROLES.indexOf(state.me.role) >= ROLES.indexOf(role);
const pubPath = (p) => p.split('/').map(enc).join('/');

async function repositories(fresh = false) {
  if (fresh || !state.reposCache) {
    const [repos, remotes] = await Promise.all([api('GET', '/repositories'), api('GET', '/remotes').catch(() => [])]);
    const urls = {};
    state.remoteOs = {};
    remotes.forEach((r) => {
      urls[r.name] = `${r.name} ${r.url || ''}`;
      state.remoteOs[r.name] = detectOs(null, urls[r.name]);
    });
    state.os = {};
    repos.forEach(({ repository: r }) => {
      const spec = r.spec || {};
      const text = [r.name, ...(spec.remotes || []).map((n) => urls[n] || n), ...(spec.publications || []).map((p) => p.path)];
      state.os[r.name] = detectOs(spec.os, text.join(' '));
    });
    state.reposCache = repos;
  }
  return state.reposCache;
}

// ----------------------------------------------------------- colour scheme

// theme.js has already set <html data-theme> from localStorage before the
// first paint; this is the switch.
const THEMES = [['fancy', N_('Fancy')], ['bright', N_('Boring bright')], ['dark', N_('Boring dark')]];

function themeSelect() {
  const current = document.documentElement.dataset.theme || 'fancy';
  return select(THEMES.map(([k, label]) => [k, T(label)]), current, {
    class: 'theme',
    'aria-label': T('Colour scheme'),
    title: T('Colour scheme'),
    onchange: (ev) => {
      const t = THEMES.some(([k]) => k === ev.target.value) ? ev.target.value : 'fancy';
      document.documentElement.dataset.theme = t;
      try { localStorage.setItem('rr-theme', t); } catch { /* private mode: lasts until reload */ }
    },
  });
}

/** The language of the UI; changing it shows the page again. */
function languageSelect() {
  return select(LANGUAGES, language(), {
    class: 'theme',
    'aria-label': T('Language'),
    title: T('Language'),
    onchange: (ev) => { setLanguage(ev.target.value); render(); },
  });
}

/** A link to another site (h() only makes links into this UI). */
function outLink(url, text) {
  const a = document.createElement('a');
  a.href = url;
  a.rel = 'noopener noreferrer';
  a.target = '_blank';
  a.textContent = text;
  return a;
}

/** The footer: where the program and the things it is made of come from. */
function credit() {
  const part = (cls, ...c) => h('span', { class: cls }, ...c);
  return h('footer', { class: 'credit' },
    part(null, outLink('https://github.com/joernott/rustyrepo', T('Rustyrepo on GitHub')), ' (BSD-3-Clause)'),
    part(null, T('Written in'), ' ', outLink('https://www.rust-lang.org', 'Rust'), ' ', T('with'), ' ', outLink('https://claude.com/claude-code', 'Claude'), ' (Anthropic)'),
    part(null, T('Font “Alte DIN 1451 Mittelschrift” by'), ' ', outLink('https://www.peter-wiegel.de', 'Peter Wiegel'), ' (', h('a', { href: '/ui/assets/OFL.txt', target: '_blank', rel: 'noopener' }, 'SIL Open Font License'), ')'),
    // The wording the licence of the texture asks for stays English.
    part('fancy-only', T('Rust texture'), ' ', outLink('https://www.magnific.com', 'designed by ArthurHidden - Magnific.com')),
    part(null, T('Logos of operating systems are trademarks of their owners')));
}

// ---------------------------------------------------- toasts and dialogs

function toast(text, kind = 'ok', extra) {
  let box = document.getElementById('toasts');
  if (!box) {
    box = h('div', { id: 'toasts', class: 'toasts' });
    document.body.append(box);
  }
  const t = msg(kind, text, extra ? [' ', extra] : null);
  add(box, t);
  setTimeout(() => t.remove(), kind === 'error' ? 10000 : 6000);
}

function dialog(title, body, buttons) {
  return new Promise((resolve) => {
    const d = h('dialog', { 'aria-label': title });
    const done = (v) => { d.close(); d.remove(); resolve(v); };
    d.addEventListener('cancel', () => done(undefined));
    append(d, [h('h2', null, title), body, h('div', { class: 'buttons' },
      buttons.map(([label, value, cls]) => h('button', { type: 'button', class: cls, onclick: () => done(value) }, label)))]);
    document.body.append(d);
    d.showModal();
  });
}

/** Asks before an action; `danger` for deleting (the default button text). */
const confirmBox = (title, text, ok, danger = !ok) =>
  dialog(title, h('p', null, text), [[T('Cancel'), false], [ok || T('Delete'), true, danger ? 'primary danger' : 'primary']]);

function showSecret(title, secret, note) {
  const field = h('input', { value: secret, readonly: true, class: 'mono', 'aria-label': T('secret') });
  const copy = h('button', {
    type: 'button',
    onclick: async () => {
      field.select();
      try { await navigator.clipboard.writeText(secret); copy.textContent = T('Copied'); } catch { document.execCommand('copy'); }
    },
  }, T('Copy'));
  return dialog(title, h('div', null, h('p', null, note), h('div', { class: 'inline' }, field, copy)), [[T('Done'), true, 'primary']]);
}

/** Runs an action from a button: disables it meanwhile, reports errors. */
async function busy(button, fn) {
  if (button) button.disabled = true;
  try {
    return await fn();
  } catch (e) {
    toast(e.message, 'error');
    return undefined;
  } finally {
    if (button && button.isConnected) button.disabled = false;
  }
}

async function startJob(button, path, body, what) {
  const r = await busy(button, () => api('POST', path, body));
  if (r && r.job) toast(T('{what}: job #{job} started.', { what, job: r.job }), 'ok', jobLink(r.job));
  return r;
}

// ----------------------------------------------------------------- router

const routes = [
  [/^\/login$/, pageLogin, true],
  [/^\/$/, pageDashboard],
  [/^\/repositories$/, pageRepositories],
  [/^\/repositories\/new$/, (el) => pageRepoEdit(el, null)],
  [/^\/repositories\/([^/]+)\/edit$/, (el, m) => pageRepoEdit(el, m[1])],
  [/^\/repositories\/([^/]+)$/, (el, m, q) => pageRepository(el, m[1], q)],
  [/^\/remotes$/, pageRemotes],
  [/^\/remotes\/new$/, (el) => pageRemoteEdit(el, null)],
  [/^\/remotes\/([^/]+)\/edit$/, (el, m) => pageRemoteEdit(el, m[1])],
  [/^\/remotes\/([^/]+)$/, (el, m) => pageRemote(el, m[1])],
  [/^\/monitors$/, pageMonitors],
  [/^\/monitors\/new$/, (el) => pageMonitorEdit(el, null)],
  [/^\/monitors\/([^/]+)\/edit$/, (el, m) => pageMonitorEdit(el, m[1])],
  [/^\/monitors\/([^/]+)$/, (el, m) => pageMonitor(el, m[1])],
  [/^\/snapshots\/(\d+)$/, (el, m, q) => pageSnapshot(el, Number(m[1]), q)],
  [/^\/publications$/, pagePublications],
  [/^\/jobs$/, (el, m, q) => pageJobs(el, q)],
  [/^\/jobs\/(\d+)$/, (el, m) => pageJob(el, Number(m[1]))],
  [/^\/keys$/, pageKeys],
  [/^\/storage$/, pageStorage],
  [/^\/access$/, pageAccess],
  [/^\/account$/, pageAccount],
  [/^\/audit$/, (el, m, q) => pageAudit(el, q)],
  [/^\/docs(?:\/([^/]+))?(?:\/([^/]+))?(?:\/([^/]+))?$/, (el, m) => pageDocs(el, m[1], m[2], m[3])],
];

function go(hash) {
  if (location.hash === hash) render();
  else location.hash = hash;
}

function parseHash() {
  const raw = location.hash.replace(/^#/, '') || '/';
  const [path, qs] = raw.split('?');
  return { path: path.split('/').map((s) => { try { return decodeURIComponent(s); } catch { return s; } }).join('/'), raw: path, query: new URLSearchParams(qs || '') };
}

function stopPage() {
  state.timers.forEach(clearInterval);
  state.timers = [];
  state.streams.forEach((s) => s.close());
  state.streams = [];
}

/** Calls fn every ms while the page is shown and the tab is visible. */
function every(ms, fn) {
  state.timers.push(setInterval(() => { if (!document.hidden) fn().catch(() => {}); }, ms));
}

async function loadMe() {
  try {
    state.me = await api('GET', '/auth/me', undefined, { allow401: true });
  } catch {
    state.me = null;
  }
}

async function render() {
  stopPage();
  const { path, raw, query } = parseHash();
  const app = document.getElementById('app');
  if (!state.me && path !== '/login') {
    await loadMe();
    if (!state.me) { go('#/login'); return; }
  }
  const found = routes.map(([re, fn, pub]) => [raw.match(re), fn, pub]).find(([m]) => m);
  const content = h('main', { id: 'main' });
  if (found && found[2]) fill(app, content);
  else fill(app, layout(path, content));
  if (!found) { add(content, msg('error', T('Page not found.'), ' '), link('#/', T('Go to the dashboard'))); return; }
  const m = found[0].map((x, i) => (i === 0 || x === undefined ? x : decodeURIComponent(x)));
  try {
    // The logos next to repository names need the list of repositories.
    if (state.me && !found[2] && !state.reposCache) await repositories().catch(() => {});
    await found[1](content, m, query);
  } catch (e) {
    if (e.status !== 401) fill(content, msg('error', e.message));
  }
  document.title = `${(content.querySelector('h1') || {}).textContent || 'Rustyrepo'} · Rustyrepo`;
}

function layout(path, content) {
  const me = state.me;
  const items = [
    ['#/', T('Dashboard'), (p) => p === '/'],
    ['#/repositories', T('Repositories')],
    ['#/remotes', T('Remotes')],
    ['#/monitors', T('Monitors')],
    ['#/publications', T('Publications')],
    ['#/jobs', T('Jobs')],
    ['#/keys', T('Signing keys')],
    can('operator') ? ['#/storage', T('Storage')] : null,
  ].filter(Boolean);
  const admin = [['#/access', T('Access')], ['#/audit', T('Audit log')]];
  const navLink = ([href, label, match]) => {
    const p = href.slice(1);
    const active = match ? match(path) : path === p || path.startsWith(`${p}/`) || (p === '/repositories' && path.startsWith('/snapshots'));
    return h('a', { href, class: active ? 'active' : '' }, label);
  };
  const logout = h('button', { type: 'button', class: 'small', onclick: () => doLogout(logout) }, T('Log out'));
  return h('div', { class: 'page' },
    h('header', { class: 'top' },
      h('a', { class: 'brand', href: '#/' }, h('img', { src: 'logo.svg', alt: '' }), h('span', null, 'Rustyrepo')),
      spacer(),
      h('span', { class: 'who' }, me.kind === 'root' ? null : link('#/account', h('b', null, me.principal)),
        me.kind === 'root' ? h('b', null, 'root') : null, ' · ', valueLabel(me.role)),
      languageSelect(),
      themeSelect(),
      logout),
    h('div', { class: 'shell' },
      h('nav', { class: 'side', 'aria-label': T('Main') },
        items.map(navLink),
        can('admin') ? [h('div', { class: 'group' }, T('Administration')), admin.map(navLink)] : null,
        h('div', { class: 'group' }, T('Help')), navLink(['#/docs', T('Documentation')])),
      content),
    credit(),
    // Notices that stay while pages change: a bar at the bottom of the window.
    h('div', { class: 'notices' },
      me.break_glass ? h('div', { class: 'banner', role: 'alert' }, T('Break-glass login as root: every action is audited. Log out when done.')) : null));
}

async function doLogout(button) {
  const r = await busy(button, () => api('POST', '/auth/logout', {}));
  state.me = null;
  state.reposCache = null;
  if (r && r.logout_url && /^https?:\/\//.test(r.logout_url)) location.href = r.logout_url;
  else go('#/login');
}

// ------------------------------------------------------------------ login

async function pageLogin(el, m, q) {
  await loadMe();
  if (state.me) { go('#/'); return; }
  const p = await api('GET', '/auth/providers');
  const error = h('div');
  if (q.get('error')) add(error, msg('error', q.get('error')));
  const box = h('div', { class: 'login' });
  const brand = h('div', { class: 'brand' }, h('img', { src: 'logo.svg', alt: '' }), h('span', null, 'Rustyrepo'));
  const parts = [];
  if (p.oidc) {
    parts.push(h('a', { class: 'button primary wide', href: `/api/v1/auth/oidc/login?return_to=${enc('/ui/')}`, id: 'oidc-login' },
      T('Log in with {provider}', { provider: p.oidc.display_name || T('single sign-on') })));
  }
  if (p.ldap) parts.push(passwordForm(null, error, T('Log in')));
  if (p.root) {
    const form = passwordForm('root', error, T('Log in as root'));
    parts.push(h('details', { class: 'small' }, h('summary', { class: 'muted' }, T('Break-glass account (root)')), form));
  }
  if (!parts.length) parts.push(msg('warn', T('No login method is available from your network.')));
  const joined = [];
  parts.forEach((x, i) => {
    if (i > 0 && !(x.tagName === 'DETAILS')) joined.push(h('div', { class: 'or' }, T('or')));
    joined.push(x);
  });
  add(box, panel(null, brand, h('h1', { class: 'sr-only' }, T('Log in')), error, joined));
  const theme = themeSelect();
  theme.id = 'login-theme';
  const lang = languageSelect();
  lang.id = 'login-language';
  add(el, box, h('div', { class: 'login-foot' },
    h('label', { for: lang.id }, T('Language')), lang,
    h('label', { for: theme.id }, T('Colour scheme')), theme), credit());
}

function passwordForm(fixedUser, error, label) {
  const user = input({ name: 'username', autocomplete: 'username', required: true, value: fixedUser || '', disabled: !!fixedUser });
  const pass = input({ type: 'password', name: 'password', autocomplete: 'current-password', required: true });
  const submit = h('button', { type: 'submit', class: 'primary wide' }, label);
  return h('form', {
    onsubmit: async (ev) => {
      ev.preventDefault();
      fill(error);
      submit.disabled = true;
      try {
        await api('POST', '/auth/login', { username: fixedUser || user.value.trim(), password: pass.value }, { allow401: true });
        await loadMe();
        go('#/');
      } catch (e) {
        fill(error, msg('error', e.message));
        pass.value = '';
        pass.focus();
      } finally {
        submit.disabled = false;
      }
    },
  }, fixedUser ? null : field(T('User name'), user), field(fixedUser ? T('Root password') : T('Password'), pass), submit);
}

// ---------------------------------------------------------- documentation
// docs/README.md and docs/<guide>/NN.Title.md, compiled into the program.
// Pages: #/docs, #/docs/<guide> (00.Overview.md), #/docs/<guide>/<chapter>
// and #/docs/<guide>/<chapter>/<heading>.

const DOCS = [
  ['admin-guide', N_('Administration guide'), N_('Installation, configuration, daily operations, troubleshooting.')],
  ['vendor-repositories', N_('Vendor repositories'), N_('Mirroring repositories that need a login or give partial access.')],
  ['auth', N_('Authentication'), N_('Roles, the root account, LDAP, OIDC, API tokens.')],
  ['security', N_('Security'), N_('Threat model, TLS, keys, hardening.')],
  ['migration', N_('Migration'), N_('Coming from reposync, createrepo_c, debmirror, apt-mirror or rsync.')],
  ['api', N_('REST API'), N_('Endpoints, authentication, examples.')],
];
const NAV_LINE = /^\[↑ Overview\]\(.*$/;

/** [{ path, title }] of all documents, in reading order. */
async function docIndex() {
  if (!state.docIndex) {
    const r = await fetch('docs/index.json', { credentials: 'same-origin' });
    if (!r.ok) throw new Error(T('The documentation could not be loaded ({status}).', { status: r.status }));
    state.docIndex = await r.json();
  }
  return state.docIndex;
}

/** The chapters of a guide: [{ path, stem, title }] without the overview. */
function docChapters(index, guide) {
  return index.filter((d) => d.path.startsWith(`${guide}/`) && !d.path.endsWith('/00.Overview.md'))
    .map((d) => ({ ...d, title: plainMarkdown(d.title), stem: d.path.slice(guide.length + 1, -3) }));
}

/** The text of a document without tool markers, navigation lines and title. */
async function docText(path) {
  if (!state.docs[path]) {
    const r = await fetch(`docs/${path}`, { credentials: 'same-origin' });
    if (!r.ok) throw new Error(T('The document {path} could not be loaded ({status}).', { path, status: r.status }));
    let text = (await r.text()).replace(/^<!--.*-->\n/gm, '');
    const lines = text.split('\n').filter((l) => !NAV_LINE.test(l));
    while (lines.length && ['', '---'].includes(lines[lines.length - 1].trim())) lines.pop();
    const first = lines.findIndex((l) => l.trim());
    if (first >= 0 && /^# /.test(lines[first])) lines.splice(first, 1);
    text = lines.join('\n');
    state.docs[path] = text;
  }
  return state.docs[path];
}

/** The page of a document path (`auth/05.LDAP.md`), with a heading. */
function docRoute(path, anchor) {
  if (path === 'README.md') return '#/docs';
  const [guide, file] = path.split('/');
  const stem = file.replace(/\.md$/, '');
  if (stem === '00.Overview' && !anchor) return `#/docs/${guide}`;
  return `#/docs/${guide}/${stem}${anchor ? `/${anchor}` : ''}`;
}

/** Where a link in document `from` leads: another document, a heading, the web. */
function docHref(from, target) {
  if (/^https?:\/\//.test(target)) return { href: target, external: true };
  const [file, anchor] = target.split('#');
  if (!file) return { href: docRoute(from, anchor) };
  const parts = from.split('/').slice(0, -1);
  for (const seg of file.split('/')) {
    if (seg === '..') { if (!parts.length) return null; parts.pop(); } else if (seg && seg !== '.') parts.push(seg);
  }
  const path = parts.join('/');
  if (!(state.docIndex || []).some((d) => d.path === path)) return null;
  return { href: docRoute(path, anchor) };
}

/** h() for the Markdown renderer; links to other sites get their real address. */
function docEl(tag, attrs, ...children) {
  const a = { ...(attrs || {}) };
  const external = a['data-external'];
  delete a['data-external'];
  const el = h(tag, a, ...children);
  if (external && /^https?:\/\//.test(external)) el.href = external;
  return el;
}

/** Up, back and forward between the chapters of a guide. */
function docNav(guide, chapters, i) {
  const prev = chapters[i - 1];
  const next = chapters[i + 1];
  return h('nav', { class: 'doc-nav', 'aria-label': T('Chapters') },
    h('a', { class: 'button small', href: `#/docs/${guide}`, rel: 'up' }, `↑ ${T('Overview')}`),
    prev ? h('a', { class: 'button small', href: `#/docs/${guide}/${prev.stem}`, rel: 'prev' }, `← ${prev.title}`) : null,
    h('span', { class: 'spacer' }),
    next ? h('a', { class: 'button small', href: `#/docs/${guide}/${next.stem}`, rel: 'next' }, `${next.title} →`) : null);
}

/** [path, heading] of a heading of an older address (#/docs/<guide>/<heading>). */
async function findHeading(index, guide, anchor) {
  for (const c of [{ path: `${guide}/00.Overview.md`, title: '' }, ...docChapters(index, guide)]) {
    if (c.title && docHeadings(`# ${c.title}`)[0].slug === anchor) return [c.path, ''];
    if (docHeadings(await docText(c.path)).some((x) => x.slug === anchor)) return [c.path, anchor];
  }
  return null;
}

async function pageDocs(el, guide, chapter, anchor) {
  const index = await docIndex();
  const doc = DOCS.find(([n]) => n === guide);
  if (!doc) {
    add(el, h('div', { class: 'head' }, title([], T('Documentation'))),
      h('p', { class: 'muted' }, T('The documentation that was shipped with this version of the program.'),
        language() === 'en' ? null : [' ', T('It is written in English.')]),
      DOCS.map(([n, label, about]) => h('section', { class: 'guide' },
        h('h2', { class: 'plate' }, link(`#/docs/${n}`, T(label))),
        panel(null, h('p', { class: 'muted small' }, T(about)),
          h('ul', { class: 'toc' }, docChapters(index, n).map((c) => h('li', null, link(`#/docs/${n}/${c.stem}`, c.title))))))));
    return;
  }
  const chapters = docChapters(index, guide);
  let i = chapters.findIndex((c) => c.stem === chapter);
  if (chapter && chapter !== '00.Overview' && i < 0) {
    // An address from before the documents were split: a heading of the guide.
    const found = await findHeading(index, guide, chapter);
    if (found) { location.replace(docRoute(...found)); return; }
  }
  const path = i >= 0 ? chapters[i].path : `${guide}/00.Overview.md`;
  const text = await docText(path);
  const body = h('article', { class: 'doc panel' });
  renderMarkdown(body, text, docEl, (t) => docHref(path, t));
  const sections = i >= 0 ? docHeadings(text).filter((x) => x.level === 2) : [];
  const crumbs = [link('#/docs', T('Documentation'))];
  if (i >= 0) crumbs.push(link(`#/docs/${guide}`, T(doc[1])));
  add(el, h('div', { class: 'head' }, title(crumbs, i >= 0 ? chapters[i].title : T(doc[1]))),
    h('nav', { class: 'tabs' }, DOCS.map(([n, label]) => h('a', { href: `#/docs/${n}`, class: n === guide ? 'active' : '' }, T(label)))),
    i >= 0 ? docNav(guide, chapters, i) : null,
    sections.length > 1 ? h('details', { class: 'panel doc-toc', open: !anchor }, h('summary', null, T('Contents')),
      h('ul', { class: 'toc' }, sections.map((x) => h('li', null, link(docRoute(path, x.slug), x.text))))) : null,
    body,
    i >= 0 ? docNav(guide, chapters, i) : null);
  if (chapter && chapter !== '00.Overview' && i < 0) add(body, msg('warn', T('This guide has no chapter “{chapter}”.', { chapter })));
  const target = anchor && document.getElementById(`doc-${anchor}`);
  if (target) target.scrollIntoView();
  else if (anchor) add(body, msg('warn', T('This chapter has no section “{anchor}”.', { anchor })));
  else window.scrollTo(0, 0);
}

// -------------------------------------------------------------- dashboard

function repoRows(repos) {
  return repos.map(({ repository: r, latest_snapshot: s, last_job: j }) => {
    const sync = can('operator') && h('button', {
      type: 'button', class: 'small', onclick: (ev) => startJob(ev.target, `/repositories/${enc(r.name)}/sync`, {}, T('Sync {name}', { name: r.name })),
    }, T('Sync'));
    return h('tr', null,
      td(null, repoLink(r.name)),
      td(null, r.format),
      td(null, (r.spec || {}).strategy || r.strategy),
      td(null, j ? [stateBadge(j.state), ' ', h('span', { class: 'muted small' }, valueLabel(j.kind), ' ', when(j.finished_at || j.created_at))] : h('span', { class: 'muted' }, T('never'))),
      td(null, s ? [snapLink(s.id), h('span', { class: 'muted small' }, ` · ${packages(s.summary.packages)} · `, when(s.created_at))] : '–'),
      td('mono small', r.spec.schedule || ''),
      td('actions', sync));
  });
}

const repoHeaders = () => [T('Repository'), T('Type'), T('Strategy'), T('Last job'), T('Latest snapshot'), T('Schedule'), ''];
const packages = (n) => (n === undefined || n === null ? T('? packages') : Tn(n, '{n} package', '{n} packages'));

function jobRows(jobs) {
  return jobs.map((j) => h('tr', null,
    td(null, jobLink(j.id)),
    td(null, valueLabel(j.kind)),
    td(null, repoLink(j.repository)),
    td(null, stateBadge(j.state)),
    td('small', j.requested_by),
    td('small', when(j.created_at)),
    td('num small', jobDuration(j)),
    td('small muted', j.error ? j.error.slice(0, 160) : '')));
}
const jobHeaders = () => [T('Job'), T('Kind'), T('Repository'), T('State'), T('Requested by'), T('Created'), [T('Duration'), 'num'], ''];

async function pageDashboard(el) {
  const maint = can('operator') ? [
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/verify', {}, T('Verify pool')) }, T('Verify pool')),
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/gc', {}, T('Garbage collection')) }, T('Collect garbage')),
  ] : null;
  const body = h('div');
  add(el, h('div', { class: 'head' }, title([], T('Dashboard'), HELP.dashboard), spacer(), maint), body);
  const refresh = async () => {
    const [st, repos, jobs] = await Promise.all([api('GET', '/status'), repositories(true), api('GET', '/jobs?limit=10')]);
    const disk = st.disk;
    const usedPct = disk && disk.total_bytes ? Math.round(100 * (1 - disk.free_bytes / disk.total_bytes)) : null;
    fill(body, 
      st.warnings && st.warnings.length ? panel(T('Needs attention'), h('ul', { class: 'warnings' }, st.warnings.map((w) => h('li', null,
        badge(warningKind(w.kind), ['root_login', 'job_failed', 'verify_failed', 'monitor_failed'].includes(w.kind) ? 'bad' : (w.kind === 'monitor' ? 'info' : 'warn')), ' ', warningText(w), ' ',
        w.job ? jobLink(w.job) : null, w.remote ? link(`#/remotes/${enc(w.remote)}`, T('skip report')) : null,
        w.monitor ? link(`#/monitors/${enc(w.monitor)}`, T('monitor')) : null,
        w.kind === 'root_login' && can('admin') ? link('#/audit?action=root.', T('audit log')) : null,
        attentionButtons(w, refresh))))) : null,
      h('div', { class: 'cards' },
        card(T('Repositories'), st.repositories),
        card(T('Jobs running'), Array.isArray(st.jobs_running) ? st.jobs_running.length : st.jobs_running, T('{n} queued', { n: st.jobs_queued })),
        disk ? card(T('Disk free'), fmt.bytes(disk.free_bytes), T('of {total}', { total: fmt.bytes(disk.total_bytes) }),
          h('div', { class: `meter ${usedPct > 90 ? 'bad' : ''}`, title: T('{pct}% used', { pct: usedPct }) }, h('div', { style: `width:${usedPct}%` }))) : null,
        card(T('Version'), st.version, T('up {d}', { d: fmt.dur(st.uptime_seconds) }))),
      panel(T('Repositories'), table(repoHeaders(), repoRows(repos), T('No repositories yet.'))),
      panel(T('Recent jobs'), table(jobHeaders(), jobRows(jobs), T('No jobs yet.'))));
  };
  await refresh();
  every(5000, refresh);
}

// ---------------------------------------------------------------- storage

async function pageStorage(el) {
  if (!can('operator')) { add(el, msg('error', T('This page needs the operator role.'))); return; }
  const body = h('div');
  const load = async (button) => {
    const u = await busy(button, () => api('GET', '/maintenance/usage'));
    if (!u) return;
    const rows = u.repositories.map((r) => h('tr', null,
      td(null, link(`#/repositories/${enc(r.name)}`, r.name)), td('num', String(r.snapshots)), td('num', String(r.blobs)),
      td('num', fmt.bytes(r.bytes)), td('num', fmt.bytes(r.exclusive_bytes))));
    fill(body,
      h('div', { class: 'cards' },
        card(T('Pool'), fmt.bytes(u.pool.bytes), files(u.pool.blobs)),
        card(T('Referenced'), fmt.bytes(u.referenced.bytes), files(u.referenced.blobs)),
        card(T('Unreferenced'), fmt.bytes(u.unreferenced.bytes), T('{files}, freed by garbage collection', { files: files(u.unreferenced.blobs) })),
        u.disk ? card(T('Disk free'), fmt.bytes(u.disk.free_bytes), T('of {total}', { total: fmt.bytes(u.disk.total_bytes) })) : null),
      panel(T('Repositories'), h('p', { class: 'muted small' },
        T('Files referenced by all snapshots and uploads of a repository. "Only here" is what no other repository shares: roughly what deleting it would free.')),
      table([T('Repository'), [T('Snapshots'), 'num'], [T('Files'), 'num'], [T('Size'), 'num'], [T('Only here'), 'num']], rows, T('No repositories yet.'))));
  };
  const reload = h('button', { type: 'button', onclick: (ev) => load(ev.target) }, T('Refresh'));
  add(el, h('div', { class: 'head' }, title([], T('Storage'), HELP.storage), spacer(),
    reload,
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/verify', {}, T('Verify pool')) }, T('Verify pool')),
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/gc', { dry_run: true }, T('Garbage collection dry run')) }, T('Dry run')),
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/gc', {}, T('Garbage collection')) }, T('Collect garbage'))),
  h('p', { class: 'muted small' }, T('Garbage collection removes files no snapshot or upload refers to (after one hour), unused publication trees, stale temporary files and old jobs. The dry run only reports; its job shows the numbers.')),
  body);
  await load(reload);
}

const WARNING_KINDS = {
  root_login: N_('root login'),
  job_failed: N_('job failed'),
  verify_failed: N_('verify failed'),
  newly_inaccessible: N_('newly inaccessible'),
  disk_low: N_('disk low'),
  monitor: N_('new version'),
  monitor_failed: N_('monitor failed'),
};
const warningKind = (k) => (WARNING_KINDS[k] ? T(WARNING_KINDS[k]) : k.replace(/_/g, ' '));

/** A warning of /status in the language of the UI; the server's English text otherwise. */
function warningText(w) {
  switch (w.kind) {
    case 'root_login':
      return Tn(w.count, '{n} break-glass root login in the last 24 hours', '{n} break-glass root logins in the last 24 hours');
    case 'job_failed':
      return w.error === undefined ? w.message : T('{repo}: {kind} failed: {error}', { repo: w.repository, kind: valueLabel(w.job_kind), error: w.error });
    case 'verify_failed':
      return w.corrupt === undefined ? w.message : T('Pool verification found {corrupt} corrupt and {missing} missing files', { corrupt: w.corrupt, missing: w.missing });
    case 'newly_inaccessible':
      return Tn(w.count, '{remote}: {n} package became inaccessible in the last 7 days', '{remote}: {n} packages became inaccessible in the last 7 days', { remote: w.remote });
    case 'disk_low':
      return w.free_bytes === undefined ? w.message : T('Only {free} free on the data file system', { free: fmt.bytes(w.free_bytes) });
    case 'monitor':
      return T('{package} {version} is available upstream ({repository} has {current}).', { package: w.package, version: w.version, repository: w.repository, current: w.current || T('none') });
    case 'monitor_failed':
      return T('Monitor {name}: {error}', { name: w.monitor, error: w.error });
    default:
      return w.message;
  }
}

/** Buttons of an entry of "needs attention": run a monitor's action, acknowledge. */
function attentionButtons(w, refresh) {
  if (!w.key || !can('operator')) return null;
  const run = w.kind === 'monitor' && w.action ? h('button', {
    type: 'button', class: 'small primary',
    onclick: async (ev) => {
      const r = await busy(ev.target, () => api('POST', `/monitors/${enc(w.monitor)}/run`, {}));
      if (!r) return;
      if (r.ok) toast(T('{monitor}: {result}', { monitor: w.monitor, result: r.result }), 'ok');
      else toast(r.error, 'error');
      await refresh();
    },
  }, T('Run action')) : null;
  const ack = h('button', {
    type: 'button', class: 'small',
    title: w.kind === 'monitor' ? T('No action for this version') : T('Remove this entry'),
    onclick: async (ev) => {
      if (await busy(ev.target, () => api('POST', '/attention/ack', { key: w.key })) !== undefined) await refresh();
    },
  }, T('Acknowledge'));
  return h('span', { class: 'attention-actions' }, run, ack);
}

const files = (n) => Tn(n, '{n} file', '{n} files');

function card(label, value, sub, extra) {
  return h('div', { class: 'card' }, h('div', { class: 'label' }, label), h('div', { class: 'value' }, String(value)),
    sub ? h('div', { class: 'sub' }, sub) : null, extra);
}

// ----------------------------------------------------------- repositories

async function pageRepositories(el) {
  const body = h('div');
  add(el, h('div', { class: 'head' }, title([], T('Repositories'), HELP.repositories), spacer(),
    can('admin') ? link('#/repositories/new', h('span', { class: 'button primary' }, T('New repository'))) : null), body);
  const refresh = async () => {
    fill(body, panel(null, table(repoHeaders(), repoRows(await repositories(true)), T('No repositories yet.'))));
  };
  await refresh();
  every(5000, refresh);
}

async function pageRepository(el, name, q) {
  const [detail, all] = await Promise.all([api('GET', `/repositories/${enc(name)}`), repositories(true)]);
  const row = (all.find((r) => r.repository.name === name) || {}).repository || {};
  const spec = detail.spec;
  const uploads = spec.strategy === 'hosted' || (spec.sources || []).includes('upload');
  const tab = q.get('tab') || 'overview';
  const tabs = [['overview', T('Overview')], ['snapshots', T('Snapshots')], uploads ? ['uploads', T('Uploads')] : null, ['deps', T('Dependencies')], ['jobs', T('Jobs')]].filter(Boolean);
  const actions = [];
  if (can('operator')) {
    actions.push(h('button', { type: 'button', class: 'primary', onclick: (ev) => startJob(ev.target, `/repositories/${enc(name)}/sync`, {}, T('Sync {name}', { name })) }, T('Sync now')));
    actions.push(h('button', { type: 'button', onclick: (ev) => startJob(ev.target, `/repositories/${enc(name)}/sync`, { force: true }, T('Forced sync of {name}', { name })) }, T('Force sync')));
  }
  if (can('admin')) {
    actions.push(link(`#/repositories/${enc(name)}/edit`, h('span', { class: 'button' }, T('Edit'))));
    actions.push(h('button', {
      type: 'button', class: 'danger',
      onclick: async (ev) => {
        if (!await confirmBox(T('Delete {name}?', { name }), T('The repository, its snapshots and its publications are removed. Clients using it stop working.'))) return;
        if (await busy(ev.target, () => api('DELETE', `/repositories/${enc(name)}`)) !== undefined) {
          toast(T('Repository {name} deleted.', { name }));
          go('#/repositories');
        }
      },
    }, T('Delete')));
  }
  const body = h('div');
  add(el, 
    h('div', { class: 'head' }, title([link('#/repositories', T('Repositories'))], [osIcon(state.os[name]), name], HELP.repository), badge(row.format || spec.type || ''), badge(spec.strategy || 'mirror'), spacer(), actions),
    h('nav', { class: 'tabs' }, tabs.map(([k, label]) => h('a', { href: `#/repositories/${enc(name)}?tab=${k}`, class: k === tab ? 'active' : '' }, label))),
    body);
  if (tab === 'snapshots') await repoSnapshots(body, name, detail);
  else if (tab === 'uploads' && uploads) await repoUploads(body, name);
  else if (tab === 'deps') repoDeps(body, name, row, all);
  else if (tab === 'jobs') {
    const refresh = async () => fill(body, panel(null, table(jobHeaders(), jobRows(await api('GET', `/jobs?repository=${enc(name)}&limit=50`)), T('No jobs yet.'))));
    await refresh();
    every(5000, refresh);
  } else repoOverview(body, name, spec, detail);
}

// Dependency closure with lookaside repositories (like dnf repoclosure).
function repoDeps(body, name, row, all) {
  const others = all.map((r) => r.repository).filter((r) => r.name !== name && (!row.format || !r.format || r.format === row.format));
  const boxes = others.map((r) => [r.name, h('input', { type: 'checkbox', value: r.name })]);
  const newest = h('input', { type: 'checkbox', checked: true });
  const result = h('div');
  const run = async (button) => {
    const look = boxes.filter(([, b]) => b.checked).map(([n]) => n).join(',');
    const r = await busy(button, () => api('GET', `/repositories/${enc(name)}/closure?newest=${newest.checked}&lookaside=${enc(look)}`));
    if (!r) return;
    const look2 = r.lookaside.map((l) => `${l.repository} (#${l.snapshot})`).join(', ');
    const rows = r.unresolved.map((u) => h('tr', null, td('mono', u.package), td('mono small', u.missing.map((m) => h('div', null, m)))));
    fill(result,
      msg(r.unresolved.length ? 'warn' : 'ok',
        look2 ? T('Snapshot #{snapshot} with {lookaside}: checked {checked}.', { snapshot: r.snapshot, lookaside: look2, checked: packages(r.checked) })
          : T('Snapshot #{snapshot}: checked {checked}.', { snapshot: r.snapshot, checked: packages(r.checked) }), ' ',
        r.unresolved.length ? Tn(r.unresolved.length, '{n} package with unresolved dependencies.', '{n} packages with unresolved dependencies.') : T('Every dependency is satisfied.')),
      r.unresolved.length ? table([T('Package'), T('Requires, but nothing provides')], rows) : null);
  };
  const button = h('button', { type: 'button', class: 'primary', onclick: (ev) => run(ev.target) }, T('Check dependencies'));
  add(body, panel(null,
    h('p', { class: 'muted small' }, T('Finds requirements of the packages in the latest snapshot that neither this repository nor the selected lookaside repositories satisfy, e.g. the distribution a vendor repository builds on. Conflicts are not checked.')),
    boxes.length ? h('fieldset', null, h('legend', null, T('Lookaside repositories')), h('div', { class: 'inline' }, boxes.map(([n, b]) => check(n, b)))) : null,
    h('div', { class: 'inline' }, check(T('Only the newest version of each package'), newest), spacer(), button)),
  result);
}

function filtersText(f) {
  if (!f) return T('none');
  const parts = [];
  if (f.architectures) parts.push(T('architectures {list}', { list: f.architectures.join(', ') }));
  if (f.include) parts.push(T('include {list}', { list: f.include.join(', ') }));
  if (f.exclude) parts.push(T('exclude {list}', { list: f.exclude.join(', ') }));
  if (f.keep_newest) parts.push(Tn(f.keep_newest, 'newest version', 'newest {n} versions'));
  if (f.newer_than) parts.push(T('built after {date}', { date: f.newer_than }));
  if (f.older_than) parts.push(T('built before {date}', { date: f.older_than }));
  return parts.join('; ') || T('none');
}

function repoOverview(body, name, spec, detail) {
  const latest = detail.latest_snapshot;
  add(body, 
    panel(T('Configuration'), kv([
      [T('Remotes'), spec.remotes && spec.remotes.length ? spec.remotes.map((r, i) => [i ? ', ' : '', link(`#/remotes/${enc(r)}`, r)]) : T('none')],
      [T('Uploads'), spec.strategy === 'hosted' || (spec.sources || []).includes('upload') ? T('allowed') : T('no')],
      [T('Strategy'), spec.strategy || 'mirror'],
      spec.resign ? [T('Re-signed'), T('yes')] : null,
      [T('Signing key'), spec.signing_key || T('none (upstream signature)')],
      [T('Schedule'), spec.schedule ? h('span', { class: 'mono' }, spec.schedule) : T('manual')],
      [T('Keep snapshots'), spec.retention && spec.retention.snapshots ? String(spec.retention.snapshots) : T('all')],
      [T('Filters'), filtersText(spec.filters)],
      [T('Latest snapshot'), latest ? [snapLink(latest.id), ` · ${packages(latest.summary.packages)} · `, when(latest.created_at)] : T('none')],
    ])),
    panel(T('Publications'), publicationsTable(detail.publications, { [detail.publications[0] ? detail.publications[0].repository_id : 0]: name }, true)));
}

function publicationsTable(pubs, names, inRepo) {
  const rows = pubs.map((p) => {
    const actions = [];
    if (!p.follow_latest && can('operator')) actions.push(promoteControl(p, names[p.repository_id]));
    if (can('admin')) {
      actions.push(h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(T('Unpublish {path}?', { path: p.path }), T('Clients get 404 for this path until it is published again (apply the repository configuration).'), T('Unpublish'))) return;
          if (await busy(ev.target, () => api('DELETE', `/publications/${pubPath(p.path)}`)) !== undefined) { toast(T('{path} unpublished.', { path: p.path })); render(); }
        },
      }, T('Unpublish')));
    }
    return h('tr', null,
      td('mono', p.path),
      inRepo ? null : td(null, repoLink(names[p.repository_id])),
      td(null, p.follow_latest ? badge(T('follows latest'), 'info') : badge(T('pinned'))),
      td(null, snapLink(p.snapshot_id)),
      td('small', p.published_at ? when(p.published_at) : T('not yet')),
      td('actions', actions));
  });
  const headers = inRepo ? [T('Path'), T('Mode'), T('Snapshot'), T('Published'), ''] : [T('Path'), T('Repository'), T('Mode'), T('Snapshot'), T('Published'), ''];
  return table(headers, rows, T('Not published.'));
}

function promoteControl(p, repo) {
  const sel = select([['', T('promote snapshot…')]], '', { 'aria-label': T('snapshot for {path}', { path: p.path }), class: 'small' });
  sel.style.width = 'auto';
  let loaded = false;
  const load = async () => {
    if (loaded || !repo) return;
    loaded = true;
    const snaps = await api('GET', `/repositories/${enc(repo)}/snapshots`);
    snaps.sort((a, b) => b.id - a.id).forEach((s) => {
      if (s.id !== p.snapshot_id) add(sel, h('option', { value: String(s.id) }, `#${s.id} · ${fmt.time(s.created_at)} · ${packages(s.summary.packages)}`));
    });
  };
  sel.addEventListener('focus', () => load().catch((e) => toast(e.message, 'error')));
  sel.addEventListener('mousedown', () => load().catch(() => {}));
  const button = h('button', {
    type: 'button', class: 'small',
    onclick: async () => {
      await load();
      if (!sel.value) { sel.focus(); return; }
      const r = await busy(button, () => api('PUT', `/publications/${pubPath(p.path)}`, { source: `#${sel.value}` }));
      if (r) { toast(T('{path} now serves snapshot #{snapshot}.', { path: p.path, snapshot: r.snapshot })); render(); }
    },
  }, T('Promote'));
  return h('span', null, sel, ' ', button, ' ');
}

async function repoSnapshots(body, name, detail) {
  const snaps = (await api('GET', `/repositories/${enc(name)}/snapshots`)).sort((a, b) => b.id - a.id);
  const published = {};
  detail.publications.forEach((p) => { if (p.snapshot_id) (published[p.snapshot_id] = published[p.snapshot_id] || []).push(p.path); });
  const opts = snaps.map((s) => [String(s.id), `#${s.id} · ${fmt.time(s.created_at)}`]);
  const base = select(opts, opts[1] ? opts[1][0] : '', { 'aria-label': T('base snapshot') });
  const target = select(opts, opts[0] ? opts[0][0] : '', { 'aria-label': T('target snapshot') });
  const compare = snaps.length > 1 ? panel(T('Compare'), h('form', {
    class: 'inline',
    onsubmit: (ev) => { ev.preventDefault(); go(`#/snapshots/${target.value}?base=${base.value}`); },
  }, field(T('From'), base), field(T('To'), target), h('button', { type: 'submit' }, T('Show differences')))) : null;
  const rows = snaps.map((s) => h('tr', null,
    td(null, snapLink(s.id)),
    td('small', fmt.time(s.created_at)),
    td('num', String(s.summary.packages ?? '?')),
    td('num', String(s.file_count)),
    td('num', fmt.bytes(s.total_size)),
    td('num', String((s.summary.skipped || []).length)),
    td(null, s.job_id ? jobLink(s.job_id) : '–'),
    td('small', (published[s.id] || []).map((p) => badge(p, 'ok'))),
    td('actions',
      link(`#/snapshots/${s.id}`, T('changes')),
      can('admin') && !published[s.id] ? [' ', h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(T('Delete snapshot #{id}?', { id: s.id }), T('Its files stay in the pool until garbage collection.'))) return;
          if (await busy(ev.target, () => api('DELETE', `/snapshots/${s.id}`)) !== undefined) { toast(T('Snapshot #{id} deleted.', { id: s.id })); render(); }
        },
      }, T('Delete'))] : null)));
  add(body, compare, panel(null, table([T('Snapshot'), T('Created'), [T('Packages'), 'num'], [T('Files'), 'num'], [T('Size'), 'num'], [T('Skipped'), 'num'], T('Job'), T('Published as'), ''], rows, T('No snapshots yet: sync the repository.'))));
}

async function repoUploads(body, name) {
  const list = h('div');
  const replace = h('input', { type: 'checkbox' });
  const picker = h('input', { type: 'file', multiple: true, accept: '.rpm,.deb', class: 'sr-only', id: 'upload-files' });
  const dropText = T('Drop .rpm or .deb files here, or click to choose');
  const zone = h('div', { class: 'dropzone', tabindex: '0', role: 'button', 'aria-label': T('Upload packages') }, dropText);
  const send = async (files) => {
    if (!files.length) return;
    const fd = new FormData();
    for (const f of files) fd.append('file', f, f.name);
    zone.textContent = Tn(files.length, 'Uploading {n} file…', 'Uploading {n} files…');
    const r = await busy(null, () => api('POST', `/repositories/${enc(name)}/uploads${replace.checked ? '?replace=true' : ''}`, fd));
    zone.textContent = dropText;
    if (r && r.job) { toast(T('{what}: job #{job} started.', { what: T('Upload'), job: r.job }), 'ok', jobLink(r.job)); go(`#/jobs/${r.job}`); }
  };
  zone.addEventListener('click', () => picker.click());
  zone.addEventListener('keydown', (ev) => { if (ev.key === 'Enter' || ev.key === ' ') { ev.preventDefault(); picker.click(); } });
  zone.addEventListener('dragover', (ev) => { ev.preventDefault(); zone.classList.add('over'); });
  zone.addEventListener('dragleave', () => zone.classList.remove('over'));
  zone.addEventListener('drop', (ev) => { ev.preventDefault(); zone.classList.remove('over'); send([...ev.dataTransfer.files]); });
  picker.addEventListener('change', () => send([...picker.files]));
  if (can('operator')) add(body, panel(T('Upload packages'), zone, picker, check(T('Replace packages with the same file name but different content'), replace)));

  const uploads = await api('GET', `/repositories/${enc(name)}/uploads`);
  const boxes = [];
  const rows = uploads.map((u) => {
    const cb = h('input', { type: 'checkbox', value: u.path, 'aria-label': T('select {path}', { path: u.path }) });
    boxes.push(cb);
    return h('tr', null, can('operator') ? td(null, cb) : null, td('mono small', u.path), td(null, u.nevra), td('num', fmt.bytes(u.size)), td('small', when(u.uploaded_at)), td('small', u.uploaded_by));
  });
  const remove = can('operator') && uploads.length ? h('button', {
    type: 'button', class: 'danger',
    onclick: async (ev) => {
      const paths = boxes.filter((b) => b.checked).map((b) => b.value);
      if (!paths.length) { toast(T('Select packages first.'), 'warn'); return; }
      if (!await confirmBox(Tn(paths.length, 'Remove {n} package?', 'Remove {n} packages?'), T('A new snapshot without them is created.'), T('Remove'))) return;
      const r = await startJob(ev.target, `/repositories/${enc(name)}/uploads/remove`, { patterns: paths }, T('Remove packages'));
      if (r && r.job) go(`#/jobs/${r.job}`);
    },
  }, T('Remove selected')) : null;
  add(list, table([can('operator') ? '' : null, T('File'), T('Package'), [T('Size'), 'num'], T('Uploaded'), T('By')].filter((x) => x !== null), rows, T('No uploaded packages.')));
  add(body, panel(T('Uploaded packages'), list, remove ? h('div', { class: 'buttons' }, remove) : null));
}

// ---------------------------------------------------- repository editing

const REPO_FORM_KEYS = ['name', 'type', 'os', 'remotes', 'sources', 'strategy', 'resign', 'signing_key', 'schedule', 'retention', 'filters', 'publications'];
const REMOTE_FORM_KEYS = ['name', 'type', 'url', 'mirrors', 'auth', 'gpg_keys', 'on_inaccessible', 'max_inaccessible', 'recheck_inaccessible', 'suites', 'components', 'architectures', 'sources'];

function advancedArea(spec, managed) {
  const rest = {};
  for (const [k, v] of Object.entries(spec || {})) if (!managed.includes(k)) rest[k] = v;
  return h('textarea', { rows: 4, 'aria-label': T('advanced settings'), spellcheck: 'false', value: Object.keys(rest).length ? JSON.stringify(rest, null, 2) : '' });
}

function parseAdvanced(area) {
  const t = area.value.trim();
  if (!t) return {};
  const v = JSON.parse(t);
  if (typeof v !== 'object' || Array.isArray(v) || v === null) throw new Error(T('Advanced settings must be a JSON object.'));
  return v;
}

/** Sends one remote, repository or monitor through /apply; dry runs show the changes. */
async function applySpec(kind, spec, dryRun) {
  const body = { [kind]: [spec] };
  const r = await api('POST', `/apply${dryRun ? '?dry_run=true' : ''}`, body);
  if (r.config_warning) toast(r.config_warning, 'warn');
  return r.changes.filter((c) => c.action !== 'unchanged');
}

function changesText(changes) {
  return changes.length ? changes.map((c) => `${valueLabel(c.action)} ${valueLabel(c.kind)} ${c.name}`).join(', ') : T('no changes');
}

function editActions(form, kind, build, after) {
  const out = h('div');
  // Sends the form to the server without saving: its checks run and it
  // answers what saving would change.
  const preview = h('button', {
    type: 'button',
    title: T('Checks the settings on the server and shows what saving would change. Nothing is saved.'),
    onclick: async (ev) => {
      fill(out);
      const spec = await busy(ev.target, async () => {
        try { return [await build()]; } catch (e) { add(out, msg('error', e.message)); return null; }
      });
      if (!spec) return;
      try {
        const changes = await applySpec(kind, spec[0], true);
        add(out, msg('ok', T('Dry run, nothing was saved. The settings are valid; saving would do this: {changes}.', { changes: changesText(changes) })),
          h('details', { class: 'dry-run' }, h('summary', null, T('Configuration entry that would be stored')), h('pre', null, toYaml(redactSecrets(spec[0])))));
      } catch (e) { add(out, msg('error', e.message)); }
    },
  }, T('Dry run'));
  const save = h('button', { type: 'submit', class: 'primary' }, T('Save'));
  form.addEventListener('submit', async (ev) => {
    ev.preventDefault();
    fill(out);
    save.disabled = true;
    try {
      const spec = await build();
      const changes = await applySpec(kind, spec, false);
      state.reposCache = null;
      toast(T('Saved: {changes}.', { changes: changesText(changes) }));
      after(spec);
    } catch (e) {
      add(out, msg('error', e.message));
    } finally { save.disabled = false; }
  });
  return [out, h('div', null, save, preview)];
}

async function pageRepoEdit(el, name) {
  if (!can('admin')) { add(el, msg('error', T('Editing repositories needs the admin role.'))); return; }
  const [detail, remotes, keys] = await Promise.all([
    name ? api('GET', `/repositories/${enc(name)}`) : Promise.resolve(null),
    api('GET', '/remotes'),
    api('GET', '/keys'),
  ]);
  const spec = detail ? detail.spec : {};
  const f = spec.filters || {};
  const remoteType = (n) => (remotes.find((r) => r.name === n) || {}).type;
  const STRATEGIES = {
    mirror: T('mirror – copy upstream as it is'),
    prune: T('prune – leave out inaccessible or filtered packages, sign again'),
    rebuild: T('rebuild – generate the metadata (filters, several sources, uploads)'),
    hosted: T('hosted – uploaded packages only'),
  };
  const els = {
    name: input({ value: spec.name || '', required: true, disabled: !!name, pattern: '[A-Za-z0-9_.\\-]+', autocomplete: 'off' }),
    remote: select([['', T('none – uploaded packages only')], ...remotes.map((r) => [r.name, `${r.name} (${r.type})`])], (spec.remotes || [])[0] || ''),
    type: select(['rpm', 'deb'], spec.type || remoteType((spec.remotes || [])[0]) || (detail && detail.format) || 'rpm'),
    os: select([['', T('detect from names and URLs')], ...OS.map(([id, label]) => [id, T(label)])], spec.os || ''),
    strategy: h('select'),
    uploads: h('input', { type: 'checkbox', checked: (spec.sources || []).includes('upload') }),
    resign: h('input', { type: 'checkbox', checked: !!spec.resign }),
    key: select([['', T('none')], ...keys.map((k) => k.name)], spec.signing_key || ''),
    schedule: input({ value: spec.schedule || '', placeholder: '0 */6 * * *', class: 'mono' }),
    keep: input({ type: 'number', min: 1, value: spec.retention && spec.retention.snapshots ? spec.retention.snapshots : '' }),
    arches: multiPick(f.architectures || [], ARCHES.rpm),
    include: input({ value: (f.include || []).join(', ') }),
    exclude: input({ value: (f.exclude || []).join(', ') }),
    newest: input({ type: 'number', min: 1, value: f.keep_newest || '' }),
    newer: input({ type: 'date', value: f.newer_than || '' }),
    older: input({ type: 'date', value: f.older_than || '' }),
    advanced: advancedArea(spec, REPO_FORM_KEYS),
  };
  const pubExample = () => (els.type.value === 'deb' ? 'debian/trixie' : 'el9/os/x86_64');
  const pubRows = h('tbody');
  const addPub = (p = {}) => {
    const tr = h('tr', null,
      td(null, input({ value: p.path || '', placeholder: pubExample(), class: 'mono pub-path', 'aria-label': T('publication path') })),
      td(null, h('input', { type: 'checkbox', checked: p.follow === 'latest' || (!p.path && true), 'aria-label': T('follow latest') })),
      td(null, input({ value: ((p.access || {}).allow || []).join(', '), placeholder: T('any address'), 'aria-label': T('allowed networks') })),
      td(null, input({ value: ((p.access || {}).users || []).join(', '), placeholder: T('no login'), 'aria-label': T('content users') })),
      td('actions', h('button', { type: 'button', class: 'small', onclick: () => tr.remove() }, T('Remove'))));
    add(pubRows, tr);
  };
  (spec.publications || []).forEach(addPub);
  if (!name && !(spec.publications || []).length) addPub();

  // What can be chosen depends on what was chosen before: the source
  // decides the type and the strategies, the strategy the remaining fields.
  const typeField = field(T('Type'), els.type);
  const keyField = field(T('Signing key'), els.key, ' ');
  const keyHint = keyField.querySelector('.hint');
  const scheduleField = field(T('Schedule (cron)'), els.schedule, T('Empty: only manual syncs.'));
  const uploadsRow = check(T('Also accept uploaded packages'), els.uploads);
  const resignRow = check(T('Replace the upstream signature with ours'), els.resign);
  const filterSet = h('fieldset', null, h('legend', null, T('Filters')),
    h('div', { class: 'grid3' }, field(T('Architectures'), els.arches.input, T('Empty: all'), els.arches.el), field(T('Include names'), els.include, T('Globs, comma separated')), field(T('Exclude names'), els.exclude)),
    h('div', { class: 'grid3' }, field(T('Keep newest versions'), els.newest, T('Empty: every version')), field(T('Built after'), els.newer), field(T('Built before'), els.older)));
  const strategyNote = h('div', { class: 'hint' });
  const sync = () => {
    const remote = els.remote.value;
    if (remote) els.type.value = remoteType(remote);
    els.type.disabled = !!remote;
    // A repository saved as "rebuild" without a remote keeps that name.
    const allowed = remote ? ['mirror', 'prune', 'rebuild'] : spec.strategy === 'rebuild' && !(spec.remotes || []).length ? ['hosted', 'rebuild'] : ['hosted'];
    const before = els.strategy.value || spec.strategy;
    const st = allowed.includes(before) ? before : allowed[0];
    fill(els.strategy, allowed.map((x) => h('option', { value: x }, STRATEGIES[x])));
    els.strategy.value = st;
    uploadsRow.hidden = !(st === 'rebuild' && remote);
    resignRow.hidden = st !== 'mirror';
    filterSet.hidden = st !== 'prune' && st !== 'rebuild';
    scheduleField.hidden = st === 'hosted';
    const needsKey = st === 'prune' || (st === 'mirror' && els.resign.checked);
    keyField.hidden = st === 'mirror' && !els.resign.checked;
    keyHint.textContent = needsKey ? T('Required: the changed metadata is signed with it.') : T('Signs the generated metadata. Without a key the repository is not signed.');
    fill(strategyNote, {
      mirror: T('Packages and metadata are copied unchanged; clients can keep using the upstream key.'),
      prune: T('For repositories that do not let you download everything they list, and for filters.'),
      rebuild: T('New metadata from the package files: combines remotes, filters and uploads.'),
      hosted: T('Your own packages: upload them in the web UI, with the CLI or the API. Every upload publishes a new snapshot; older versions of a package stay installable until you remove them.'),
    }[st]);
    els.arches.setOptions(ARCHES[els.type.value] || []);
    pubRows.querySelectorAll('input.pub-path').forEach((i) => { i.placeholder = pubExample(); });
  };
  for (const x of [els.remote, els.type, els.strategy, els.resign]) x.addEventListener('change', sync);

  const build = () => {
    const s = parseAdvanced(els.advanced);
    const remote = els.remote.value;
    const st = els.strategy.value;
    s.name = name || els.name.value.trim();
    if (remote) s.remotes = [remote];
    else s.type = els.type.value;
    if (els.os.value) s.os = els.os.value;
    s.strategy = st;
    if (st === 'rebuild' && (!remote || els.uploads.checked)) s.sources = ['upload'];
    if (st === 'mirror' && els.resign.checked) s.resign = true;
    if (els.key.value && !keyField.hidden) s.signing_key = els.key.value;
    if ((st === 'prune' || s.resign) && !s.signing_key) throw new Error(T('Choose a signing key (create or import one under “Signing keys”).'));
    if (st !== 'hosted' && els.schedule.value.trim()) s.schedule = els.schedule.value.trim();
    if (els.keep.value) s.retention = { snapshots: Number(els.keep.value) };
    const filters = {};
    if (!filterSet.hidden) {
      if (els.arches.values().length) filters.architectures = els.arches.values();
      if (words(els.include.value).length) filters.include = words(els.include.value);
      if (words(els.exclude.value).length) filters.exclude = words(els.exclude.value);
      if (els.newest.value) filters.keep_newest = Number(els.newest.value);
      if (els.newer.value) filters.newer_than = els.newer.value;
      if (els.older.value) filters.older_than = els.older.value;
    }
    if (Object.keys(filters).length) s.filters = filters;
    s.publications = [...pubRows.children].map((tr) => {
      const [path, follow, allow, users] = tr.querySelectorAll('input');
      if (!path.value.trim()) return null;
      const p = { path: path.value.trim().replace(/^\/+|\/+$/g, '') };
      if (follow.checked) p.follow = 'latest';
      const access = {};
      if (words(allow.value).length) access.allow = words(allow.value);
      if (words(users.value).length) access.users = words(users.value);
      if (Object.keys(access).length) p.access = access;
      return p;
    }).filter(Boolean);
    if (!s.publications.length) delete s.publications;
    return s;
  };
  const form = h('form', { class: 'panel', novalidate: true });
  const [out, buttons] = editActions(form, 'repository', build, (s) => go(`#/repositories/${enc(s.name)}`));
  append(form, [
    h('div', { class: 'grid2' }, field(T('Name'), els.name, T('Letters, digits, -, _ and .')), field(T('Packages come from'), els.remote, T('A remote is an upstream repository; create it under “Remotes” first.'))),
    h('div', { class: 'grid2' }, typeField, field(T('Operating system'), els.os, T('Only for the logo next to the name.'))),
    h('div', { class: 'field' }, h('div', { class: 'label-row' }, h('label', { for: (els.strategy.id = 'repo-strategy') }, T('Strategy')), help(HELP.strategies)), els.strategy, strategyNote),
    uploadsRow,
    resignRow,
    h('div', { class: 'grid3' }, keyField, scheduleField, field(T('Snapshots to keep'), els.keep, T('Published snapshots are always kept.'))),
    filterSet,
    h('fieldset', null, h('legend', null, T('Publications')),
      h('table', null, h('thead', null, h('tr', null, h('th', null, T('Path')), h('th', null, T('Follow latest')), h('th', null, T('Allowed networks')), h('th', null, T('Content users')), h('th'))), pubRows),
      h('button', { type: 'button', class: 'small', onclick: () => addPub({ follow: 'latest' }) }, T('Add publication')),
      h('div', { class: 'hint' }, T('Pinned publications (no “follow latest”) change only by promotion.'))),
    field(T('Advanced settings (JSON)'), els.advanced, T('Other fields of the repository, e.g. "apt" or "upload_gpg_keys", as in the configuration files.')),
    out, buttons,
  ]);
  add(el, h('div', { class: 'head' }, title([link('#/repositories', T('Repositories')), name ? repoLink(name) : null].filter(Boolean), name ? T('Edit') : T('New'), HELP.repoEdit)), form);
  sync();
}

// ---------------------------------------------------------------- remotes

async function pageRemotes(el) {
  const [remotes, repos] = await Promise.all([api('GET', '/remotes'), repositories(true)]);
  const usedBy = (n) => repos.filter((r) => (r.repository.spec.remotes || []).includes(n)).map((r) => r.repository.name);
  const rows = remotes.map((r) => h('tr', null,
    td(null, h('a', { href: `#/remotes/${enc(r.name)}`, class: 'named' }, osIcon(state.remoteOs[r.name] || detectOs(null, `${r.name} ${r.url || ''}`)), r.name)),
    td(null, r.type),
    td('mono small', r.url),
    td(null, r.auth ? badge(r.auth.type) : '–'),
    td(null, r.gpg_keys && r.gpg_keys.length ? badge(T('verified'), 'ok') : badge(T('not checked'), 'warn')),
    td(null, usedBy(r.name).map((n, i) => [i ? ', ' : '', repoLink(n)]))));
  add(el, h('div', { class: 'head' }, title([], T('Remotes'), HELP.remotes), spacer(),
    can('admin') ? link('#/remotes/new', h('span', { class: 'button primary' }, T('New remote'))) : null),
  panel(null, table([T('Remote'), T('Type'), T('URL'), T('Login'), T('Signature'), T('Used by')], rows, T('No remotes yet.'))));
}

function authText(a) {
  if (!a) return T('none');
  const where = (v, f) => (v ? T('stored (hidden)') : T('from {file}', { file: f }));
  if (a.type === 'basic') return T('user {user}, password {where}', { user: a.username, where: where(a.password, a.password_file) });
  return T('bearer token {where}', { where: where(a.token, a.token_file) });
}

async function pageRemote(el, name) {
  const r = await api('GET', `/remotes/${enc(name)}`);
  const spec = r.spec;
  const result = h('div');
  const actions = [];
  if (can('operator')) {
    actions.push(h('button', {
      type: 'button', class: 'primary',
      onclick: async (ev) => {
        fill(result, msg('warn', T('Testing…')));
        const t = await busy(ev.target, () => api('POST', `/remotes/${enc(name)}/test`, {}));
        if (!t) { fill(result); return; }
        fill(result, t.ok
          ? panel(T('Connection test'), msg('ok', T('Connection works ({secs} s).', { secs: num(t.report.duration_secs, 1) })), kv([
            [T('Upstream'), t.report.transport],
            [T('Found'), h('div', null, t.report.details.map((d) => h('div', null, d)))],
            [T('Signature'), t.report.signature ? h('span', { class: 'mono' }, T('verified, key {key}', { key: t.report.signature })) : T('not checked (no gpg_keys)')],
          ]))
          : panel(T('Connection test'), msg('error', t.error)));
      },
    }, T('Test connection')));
  }
  if (can('admin')) {
    actions.push(link(`#/remotes/${enc(name)}/edit`, h('span', { class: 'button' }, T('Edit'))));
    actions.push(h('button', {
      type: 'button', class: 'danger',
      onclick: async (ev) => {
        if (!await confirmBox(T('Delete remote {name}?', { name }), T('Repositories using it can no longer sync.'))) return;
        if (await busy(ev.target, () => api('DELETE', `/remotes/${enc(name)}`)) !== undefined) { toast(T('Remote {name} deleted.', { name })); go('#/remotes'); }
      },
    }, T('Delete')));
  }
  const skips = await api('GET', `/remotes/${enc(name)}/skips`);
  const recheck = can('operator') && skips.length ? h('button', {
    type: 'button',
    onclick: async (ev) => {
      const x = await busy(ev.target, () => api('POST', `/remotes/${enc(name)}/recheck`, {}));
      if (x) toast(Tn(x.expired, '{n} package will be requested again at the next sync.', '{n} packages will be requested again at the next sync.'));
    },
  }, T('Ask again at next sync')) : null;
  add(el, 
    h('div', { class: 'head' }, title([link('#/remotes', T('Remotes'))], [osIcon(detectOs(null, `${name} ${spec.url}`)), name], HELP.remotes), badge(spec.type), spacer(), actions),
    result,
    panel(T('Configuration'), kv([
      [T('URL'), h('span', { class: 'mono' }, spec.url)],
      spec.mirrors ? [T('Mirrors'), spec.mirrors.map((m) => h('div', { class: 'mono' }, m))] : null,
      spec.mirrorlist ? [T('Mirror list'), spec.mirrorlist] : null,
      [T('Login'), authText(spec.auth)],
      [T('Signature keys'), spec.gpg_keys && spec.gpg_keys.length ? spec.gpg_keys.map((k) => h('div', { class: 'mono' }, k)) : T('none – the metadata signature is not checked')],
      spec.suites ? [T('Suites'), spec.suites.join(', ')] : null,
      spec.components ? [T('Components'), spec.components.join(', ')] : null,
      spec.architectures ? [T('Architectures'), spec.architectures.join(', ')] : null,
      [T('Inaccessible packages'), spec.on_inaccessible === 'skip' ? T('skip (limit {limit}, ask again after {after})', { limit: spec.max_inaccessible || T('none'), after: spec.recheck_inaccessible || '7d' }) : T('fail the sync')],
      spec.proxy ? [T('Proxy'), spec.proxy] : null,
      spec.bandwidth_limit ? [T('Bandwidth limit'), `${spec.bandwidth_limit}/s`] : null,
    ])),
    panel(T('Skip report ({n})', { n: skips.length }),
      h('p', { class: 'muted small' }, T('Packages listed upstream that this remote may not download. They are left out of pruned repositories and not requested again until the recheck interval has passed.')),
      table([T('Package file'), T('Reason'), 'HTTP', T('First seen'), T('Last checked')], skips.map((s) => h('tr', null,
        td('mono small', s.path), td('small', s.reason), td('num', s.status ? String(s.status) : '–'), td('small', when(s.first_seen)), td('small', s.last_checked ? when(s.last_checked) : T('at next sync')))),
      T('No inaccessible packages.')),
      recheck));
}

async function pageRemoteEdit(el, name) {
  if (!can('admin')) { add(el, msg('error', T('Editing remotes needs the admin role.'))); return; }
  const spec = name ? (await api('GET', `/remotes/${enc(name)}`)).spec : { type: 'rpm' };
  const a = spec.auth || {};
  const stored = (a.type === 'basic' && !!a.password) || (a.type === 'bearer' && !!a.token);
  const els = {
    name: input({ value: spec.name || '', required: true, disabled: !!name, autocomplete: 'off' }),
    type: select(['rpm', 'deb'], spec.type, { disabled: !!name }),
    url: input({ value: spec.url || '', required: true, class: 'mono', placeholder: 'https://example.org/el9/os/x86_64/' }),
    mirrors: h('textarea', { rows: 2, value: (spec.mirrors || []).join('\n'), 'aria-label': T('mirrors') }),
    authType: select([['', T('none')], ['basic', T('user name and password')], ['bearer', T('bearer token')]], a.type || ''),
    user: input({ value: a.username || '', autocomplete: 'off' }),
    secret: input({ type: 'password', autocomplete: 'new-password', placeholder: stored ? T('stored – leave empty to keep') : '' }),
    secretFile: input({ value: a.password_file || a.token_file || '', class: 'mono', placeholder: '/etc/rustyrepo/secret' }),
    keys: h('textarea', { rows: 2, value: (spec.gpg_keys || []).join('\n'), class: 'mono', 'aria-label': T('signature keys') }),
    onInacc: select([['fail', T('fail the sync')], ['skip', T('skip them (strategy prune)')]], spec.on_inaccessible || 'fail'),
    maxInacc: input({ value: spec.max_inaccessible || '', placeholder: T('e.g. 60%') }),
    recheck: input({ value: spec.recheck_inaccessible || '', placeholder: '7d' }),
    suites: input({ value: (spec.suites || []).join(', '), placeholder: 'trixie, trixie-updates' }),
    components: input({ value: (spec.components || []).join(', '), placeholder: 'main' }),
    arches: multiPick(spec.architectures || [], ARCHES.deb),
    sources: h('input', { type: 'checkbox', checked: !!spec.sources }),
    advanced: advancedArea(spec, REMOTE_FORM_KEYS),
  };
  const userField = field(T('User name'), els.user);
  const debFields = h('fieldset', null, h('legend', null, T('APT')),
    h('div', { class: 'grid3' }, field(T('Suites'), els.suites), field(T('Components'), els.components, T('Empty: all')), field(T('Architectures'), els.arches.input, T('Empty: all'), els.arches.el)),
    check(T('Mirror source packages'), els.sources));
  const sync = () => {
    userField.hidden = els.authType.value !== 'basic';
    debFields.hidden = els.type.value !== 'deb';
  };
  els.authType.addEventListener('change', sync);
  els.type.addEventListener('change', sync);
  sync();
  const build = () => {
    const s = parseAdvanced(els.advanced);
    s.name = name || els.name.value.trim();
    s.type = els.type.value;
    s.url = els.url.value.trim();
    if (lines(els.mirrors.value).length) s.mirrors = lines(els.mirrors.value);
    const t = els.authType.value;
    if (t) {
      const secret = els.secret.value;
      const file = els.secretFile.value.trim();
      const [k, kf] = t === 'basic' ? ['password', 'password_file'] : ['token', 'token_file'];
      s.auth = { type: t };
      if (t === 'basic') s.auth.username = els.user.value.trim();
      if (secret) s.auth[k] = secret;
      else if (file) s.auth[kf] = file;
      else if (stored && a.type === t) s.auth[k] = '<redacted>';
      else throw new Error(t === 'basic' ? T('Give a password or a password file.') : T('Give a token or a token file.'));
    }
    if (lines(els.keys.value).length) s.gpg_keys = lines(els.keys.value);
    if (els.onInacc.value === 'skip') s.on_inaccessible = 'skip';
    if (els.maxInacc.value.trim()) s.max_inaccessible = els.maxInacc.value.trim();
    if (els.recheck.value.trim()) s.recheck_inaccessible = els.recheck.value.trim();
    if (s.type === 'deb') {
      s.suites = words(els.suites.value);
      if (words(els.components.value).length) s.components = words(els.components.value);
      if (els.arches.values().length) s.architectures = els.arches.values();
      if (els.sources.checked) s.sources = true;
    }
    return s;
  };
  const form = h('form', { class: 'panel', novalidate: true });
  const [out, buttons] = editActions(form, 'remote', build, (s) => go(`#/remotes/${enc(s.name)}`));
  append(form, [
    h('div', { class: 'grid2' }, field(T('Name'), els.name), field(T('Type'), els.type)),
    field(T('URL'), els.url, T('https://, http://, rsync://, ssh://user@host/path or file://')),
    field(T('Mirrors (one per line)'), els.mirrors, T('Same content, tried when the URL fails.')),
    h('fieldset', null, h('legend', null, T('Login')),
      h('div', { class: 'grid2' }, field(T('Method'), els.authType), userField),
      h('div', { class: 'grid2' }, field(T('Password or token'), els.secret, T('Stored encrypted; never shown again.')), field(T('…or read from file on the server'), els.secretFile))),
    field(T('Signature keys (files on the server, one per line)'), els.keys, T('When set, the upstream metadata must carry a valid signature by one of these keys.')),
    h('fieldset', null, h('legend', null, T('Packages upstream refuses (partial access)')),
      h('div', { class: 'grid3' }, field(T('When found'), els.onInacc), field(T('At most'), els.maxInacc, T('Number or percentage')), field(T('Ask again after'), els.recheck))),
    debFields,
    field(T('Advanced settings (JSON)'), els.advanced, T('Other fields as in the configuration files: tls, proxy, downloads, bandwidth_limit, timeout, retries, ssh_key, treeinfo, …')),
    out, buttons,
  ]);
  add(el, h('div', { class: 'head' }, title([link('#/remotes', T('Remotes')), name ? link(`#/remotes/${enc(name)}`, name) : null].filter(Boolean), name ? T('Edit') : T('New'), HELP.remoteEdit)), form);
}

// --------------------------------------------------------------- monitors

const SOURCE_KINDS = [
  ['github-release', N_('GitHub releases')],
  ['github-tag', N_('GitHub tags')],
  ['gitlab-release', N_('GitLab releases')],
  ['gitlab-tag', N_('GitLab tags')],
  ['regex', N_('Web page (regular expression)')],
];
const ACTION_KINDS = [
  ['', N_('none – only report')],
  ['download', N_('download and publish')],
  ['github-workflow', N_('start a GitHub workflow')],
  ['gitlab-pipeline', N_('start a GitLab pipeline')],
];
const labelOf = (list, v) => { const x = list.find(([k]) => k === v); return x ? T(x[1]) : v; };

function monitorState(m) {
  if (m.error) return badge(T('error'), 'bad');
  if (m.pending) return badge(T('new version'), 'info');
  if (!m.checked_at) return badge(T('not checked yet'));
  return badge(T('up to date'), 'ok');
}

async function pageMonitors(el) {
  const list = await api('GET', '/monitors');
  const rows = list.map((m) => h('tr', null,
    td(null, link(`#/monitors/${enc(m.spec.name)}`, m.spec.name)),
    td(null, repoLink(m.spec.repository)),
    td('mono small', m.spec.package),
    td('small', labelOf(SOURCE_KINDS, m.spec.source.type)),
    td('mono small', m.current_version || '–'),
    td('mono small', m.latest_version || '–'),
    td('small', m.checked_at ? when(m.checked_at) : T('never')),
    td(null, monitorState(m))));
  add(el, h('div', { class: 'head' }, title([], T('Monitors'), HELP.monitors), spacer(),
    can('admin') ? link('#/monitors/new', h('span', { class: 'button primary' }, T('New monitor'))) : null),
  panel(null, h('p', { class: 'muted small' }, T('Monitors watch upstream projects for new versions of packages in your repositories and report them or act on them.')),
    table([T('Monitor'), T('Repository'), T('Package'), T('Source'), T('In repository'), T('Upstream'), T('Checked'), T('State')], rows, T('No monitors yet.'))));
}

function actionText(a) {
  if (!a) return T('none – only report');
  const kind = labelOf(ACTION_KINDS, a.type);
  if (a.type === 'download') {
    return [kind, ': ', ...(a.assets ? [T('release assets matching {pattern}', { pattern: a.assets })] : []),
      ...(a.urls || []).map((u, i) => h('div', { class: 'mono small', key: i }, u))];
  }
  if (a.type === 'github-workflow') return T('{kind}: {workflow} on {ref}', { kind, workflow: a.workflow, ref: a.ref });
  return T('{kind}: on {ref}', { kind, ref: a.ref });
}

async function pageMonitor(el, name) {
  const m = await api('GET', `/monitors/${enc(name)}`);
  const spec = m.spec;
  const actions = [];
  if (can('operator')) {
    actions.push(h('button', {
      type: 'button',
      onclick: async (ev) => {
        const r = await busy(ev.target, () => api('POST', `/monitors/${enc(name)}/check`, {}));
        if (r) { toast(r.error ? T('Check failed: {error}', { error: r.error }) : T('Newest version upstream: {version}', { version: r.latest_version || '–' }), r.error ? 'error' : 'ok'); render(); }
      },
    }, T('Check now')));
    if (spec.action && m.latest_version) {
      actions.push(h('button', {
        type: 'button', class: 'primary',
        onclick: async (ev) => {
          if (!await confirmBox(T('Run the action for {version}?', { version: m.latest_version }), actionText(spec.action), T('Run action'))) return;
          const r = await busy(ev.target, () => api('POST', `/monitors/${enc(name)}/run`, {}));
          if (!r) return;
          if (r.ok) toast(r.result, 'ok'); else toast(r.error, 'error');
          render();
        },
      }, T('Run action')));
    }
  }
  if (can('admin')) {
    actions.push(link(`#/monitors/${enc(name)}/edit`, h('span', { class: 'button' }, T('Edit'))));
    actions.push(h('button', {
      type: 'button', class: 'danger',
      onclick: async (ev) => {
        if (!await confirmBox(T('Delete monitor {name}?', { name }), T('Its findings are deleted too; the repository stays as it is.'))) return;
        if (await busy(ev.target, () => api('DELETE', `/monitors/${enc(name)}`)) !== undefined) { toast(T('Monitor {name} deleted.', { name })); go('#/monitors'); }
      },
    }, T('Delete')));
  }
  const assets = Array.isArray(m.assets) ? m.assets : [];
  add(el,
    h('div', { class: 'head' }, title([link('#/monitors', T('Monitors'))], name, HELP.monitors), monitorState(m), spacer(), actions),
    m.error ? msg('error', m.error) : null,
    panel(T('Status'), kv([
      [T('Repository'), repoLink(spec.repository)],
      [T('Package'), h('span', { class: 'mono' }, spec.package)],
      [T('In repository'), m.current_version || T('none')],
      [T('Upstream'), m.latest_version ? `${m.latest_version}${m.latest_tag && m.latest_tag !== m.latest_version ? ` (${m.latest_tag})` : ''}` : '–'],
      [T('Last check'), m.checked_at ? fmt.time(m.checked_at) : T('never')],
      m.handled_version ? [T('Handled'), T('{version} by {who}, {when}', { version: m.handled_version, who: m.handled_by || '?', when: fmt.time(m.handled_at) })] : null,
      assets.length ? [T('Assets'), assets.map((a) => h('div', { class: 'mono small' }, a.name))] : null,
    ])),
    panel(T('Configuration'), kv([
      [T('Source'), labelOf(SOURCE_KINDS, spec.source.type)],
      [T('URL'), h('span', { class: 'mono' }, spec.source.url)],
      spec.source.pattern ? [T('Pattern'), h('span', { class: 'mono' }, spec.source.pattern)] : null,
      spec.source.api_url ? [T('API URL'), h('span', { class: 'mono' }, spec.source.api_url)] : null,
      [T('Login'), spec.source.token || spec.source.token_file ? T('token') : T('none')],
      [T('Schedule'), h('span', { class: 'mono' }, spec.schedule || DEFAULT_MONITOR_SCHEDULE)],
      [T('New versions'), spec.notify === false ? T('run the action at once') : T('reported under “Needs attention”')],
      [T('Action'), actionText(spec.action)],
    ])));
}

/** KEY=value lines ↔ an object. */
const pairsText = (o) => Object.entries(o || {}).map(([k, v]) => `${k}=${v}`).join('\n');
function parsePairs(text) {
  const out = {};
  for (const l of lines(text)) {
    const i = l.indexOf('=');
    if (i < 1) throw new Error(T('Expected KEY=value: {line}', { line: l }));
    out[l.slice(0, i).trim()] = l.slice(i + 1).trim();
  }
  return out;
}

/** Common patterns for the release assets of a repository's format. */
const ASSET_PATTERNS = {
  rpm: [
    ['\\.x86_64\\.rpm$', 'x86_64'],
    ['\\.aarch64\\.rpm$', 'aarch64'],
    ['\\.noarch\\.rpm$', 'noarch'],
    ['\\.(x86_64|noarch)\\.rpm$', 'x86_64 + noarch'],
    ['\\.(x86_64|aarch64|noarch|i686|ppc64le|s390x|riscv64)\\.rpm$', N_('all binary packages')],
  ],
  deb: [
    ['_amd64\\.deb$', 'amd64'],
    ['_arm64\\.deb$', 'arm64'],
    ['_all\\.deb$', 'all'],
    ['_(amd64|all)\\.deb$', 'amd64 + all'],
    ['\\.deb$', N_('all packages')],
  ],
};
const DEFAULT_TAG_PATTERN = '^(?:v|version-|release-)?(\\d+(?:\\.\\d+)*)$';
const DEFAULT_MONITOR_SCHEDULE = '0 6 * * *';

/** The API of a GitHub or GitLab project, as the server derives it. */
function forgeApi(forge, url) {
  try {
    const u = new URL(url);
    if (forge === 'github') return ['github.com', 'www.github.com'].includes(u.host) ? 'https://api.github.com' : `https://${u.host}/api/v3`;
    return `${u.protocol}//${u.host}/api/v4`;
  } catch { return ''; }
}
const forgeOf = (kind) => (kind.startsWith('github') ? 'github' : kind.startsWith('gitlab') ? 'gitlab' : '');

async function pageMonitorEdit(el, name) {
  if (!can('admin')) { add(el, msg('error', T('Editing monitors needs the admin role.'))); return; }
  const [detail, repos] = await Promise.all([name ? api('GET', `/monitors/${enc(name)}`) : Promise.resolve(null), repositories(true)]);
  const spec = detail ? detail.spec : { source: { type: 'github-release' } };
  const src = spec.source || {};
  const act = spec.action || {};
  const REDACTED = '<redacted>';
  const formats = Object.fromEntries(repos.map((r) => [r.repository.name, r.repository.format]));
  const secret = (stored) => input({ type: 'password', autocomplete: 'new-password', placeholder: stored ? T('stored – leave empty to keep') : '' });
  const els = {
    name: input({ value: spec.name || '', required: true, disabled: !!name, autocomplete: 'off' }),
    repository: select(repos.map((r) => r.repository.name), spec.repository || ''),
    package: input({ value: spec.package || '', required: true, class: 'mono', autocomplete: 'off' }),
    kind: select(SOURCE_KINDS.map(([k, l]) => [k, T(l)]), src.type),
    url: input({ value: src.url || '', required: true, class: 'mono', placeholder: 'https://github.com/owner/project' }),
    pattern: input({ value: src.pattern || '', class: 'mono' }),
    apiUrl: input({ value: src.api_url || '', class: 'mono' }),
    token: secret(src.token === REDACTED),
    tokenFile: input({ value: src.token_file || '', class: 'mono', placeholder: '/etc/rustyrepo/github.token' }),
    pre: h('input', { type: 'checkbox', checked: !!src.prereleases }),
    schedule: input({ value: spec.schedule || (name ? '' : DEFAULT_MONITOR_SCHEDULE), class: 'mono', placeholder: DEFAULT_MONITOR_SCHEDULE }),
    notify: h('input', { type: 'checkbox', checked: spec.notify !== false }),
    action: select(ACTION_KINDS.map(([k, l]) => [k, T(l)]), act.type || ''),
    assetChoice: select([], '', { 'aria-label': T('Common patterns') }),
    assets: input({ value: act.assets || '', class: 'mono', placeholder: '\\.x86_64\\.rpm$' }),
    urls: h('textarea', { rows: 2, class: 'mono', value: (act.urls || []).join('\n') }),
    replace: h('input', { type: 'checkbox', checked: !!act.replace }),
    project: input({ value: act.url || '', class: 'mono' }),
    workflow: input({ value: act.workflow || '', class: 'mono', placeholder: 'release.yml' }),
    ref: input({ value: act.ref || '', class: 'mono', placeholder: 'main' }),
    vars: h('textarea', { rows: 3, class: 'mono', value: pairsText(act.inputs || act.variables) }),
    actApi: input({ value: act.api_url || '', class: 'mono' }),
    actToken: secret(act.token === REDACTED),
    actTokenFile: input({ value: act.token_file || '', class: 'mono' }),
  };
  const kind = () => els.kind.value;
  const action = () => els.action.value;
  const actionForge = () => (action() === 'github-workflow' ? 'github' : action() === 'gitlab-pipeline' ? 'gitlab' : '');

  // Fields the server derives from others: filled in and closed until "Custom".
  const patternD = derived(els.pattern, () => (forgeOf(kind()) ? DEFAULT_TAG_PATTERN : null), !!src.pattern);
  const apiD = derived(els.apiUrl, () => (forgeOf(kind()) ? forgeApi(forgeOf(kind()), els.url.value.trim()) : undefined), !!src.api_url);
  // The action's project is the source's if both are on the same forge.
  const projectD = derived(els.project, () => (actionForge() && actionForge() === forgeOf(kind()) ? els.url.value.trim() : null), !!act.url);
  const actApiD = derived(els.actApi, () => (actionForge() ? forgeApi(actionForge(), els.project.value.trim()) : undefined), !!act.api_url);

  // Checks when a field is left.
  const NAME = /^[A-Za-z0-9_.-]+$/;
  const c = {
    name: checked(els.name, async (v) => {
      if (!NAME.test(v)) return T('Only letters, digits, -, _ and .');
      if (name) return '';
      const exists = await api('GET', `/monitors/${enc(v)}`).then(() => true, () => false);
      return exists ? T('A monitor with this name exists already.') : '';
    }),
    package: checked(els.package, async (v) => {
      if (!/^[A-Za-z0-9][A-Za-z0-9+._~-]*$/.test(v)) return T('Not a valid package name.');
      if (!els.repository.value) return '';
      const hits = await api('GET', `/repositories/${enc(els.repository.value)}/packages?q=${enc(v)}&limit=500`);
      const hit = hits.find((p) => p.name === v);
      return { ok: hit ? T('In the repository: version {version}.', { version: hit.version }) : T('Not in the repository yet.') };
    }, iconButton(searchIcon(), T('Search packages'), async () => {
      if (!els.repository.value) { toast(T('Choose a repository first.'), 'warn'); return; }
      const picked = await packageSearch(els.repository.value, els.package.value.trim());
      if (picked) { els.package.value = picked; c.package.run(); }
    })),
    url: checked(els.url, (v) => {
      const bad = FIELD_CHECKS.url(v);
      if (bad || !forgeOf(kind())) return bad;
      const path = new URL(v).pathname.split('/').filter(Boolean);
      if (forgeOf(kind()) === 'github' ? path.length !== 2 : path.length < 2) {
        return forgeOf(kind()) === 'github' ? T('Expected the project’s address, e.g. https://github.com/owner/project.') : T('Expected the project’s address, e.g. https://gitlab.com/group/project.');
      }
      return '';
    }),
    pattern: checked(els.pattern, (v) => {
      const bad = FIELD_CHECKS.regex(v);
      if (bad) return bad;
      return /\((?!\?(?!P?<))/.test(v) ? '' : T('Needs a group, e.g. ([0-9.]+), for the version.');
    }, patternD.toggle),
    apiUrl: checked(els.apiUrl, FIELD_CHECKS.url, apiD.toggle),
    tokenFile: checked(els.tokenFile, FIELD_CHECKS.path),
    schedule: checked(els.schedule, FIELD_CHECKS.cron),
    assets: checked(els.assets, FIELD_CHECKS.regex),
    urls: checked(els.urls, (v) => {
      for (const l of lines(v)) {
        const bad = FIELD_CHECKS.url(l.replace(/\{(version|tag|package)\}/g, 'x'));
        if (bad) return `${l}: ${bad}`;
      }
      return '';
    }),
    project: checked(els.project, FIELD_CHECKS.url, projectD.toggle),
    workflow: checked(els.workflow, (v) => (/\.ya?ml$|^\d+$/.test(v) ? '' : T('A file name like release.yml, or the workflow’s ID.'))),
    ref: checked(els.ref, (v) => (/^[^\s~^:?*[\\]+$/.test(v) ? '' : T('Not a valid branch or tag.'))),
    vars: checked(els.vars, (v) => { parsePairs(v); return ''; }),
    actApi: checked(els.actApi, FIELD_CHECKS.url, actApiD.toggle),
    actTokenFile: checked(els.actTokenFile, FIELD_CHECKS.path),
  };

  // Release assets: common patterns for the repository's format, or an own one.
  const syncAssetChoices = () => {
    const pats = ASSET_PATTERNS[formats[els.repository.value]] || [];
    fill(els.assetChoice, h('option', { value: '' }, T('own pattern')),
      pats.map(([v, l]) => h('option', { value: v }, `${T(l)} – ${v}`)));
    els.assetChoice.value = pats.some(([v]) => v === els.assets.value.trim()) ? els.assets.value.trim() : '';
  };
  els.assetChoice.addEventListener('change', () => {
    if (els.assetChoice.value) { els.assets.value = els.assetChoice.value; c.assets.run(); } else els.assets.focus();
  });
  els.assets.addEventListener('input', () => { els.assetChoice.value = [...els.assetChoice.options].some((o) => o.value && o.value === els.assets.value.trim()) ? els.assets.value.trim() : ''; });

  const patternField = field(T('Pattern'), els.pattern, ' ', c.pattern.el);
  const patternHint = patternField.querySelector('.hint');
  const apiHint = h('span');
  const preField = check(T('Count pre-releases'), els.pre);
  const download = h('fieldset', null, h('legend', null, T('Download')),
    h('div', { class: 'grid2' },
      field(T('Release assets (regular expression)'), els.assets, T('Releases only: the assets whose names match are downloaded.'),
        h('div', { class: 'stack' }, els.assetChoice, c.assets.el)),
      field(T('Or URLs (one per line)'), els.urls, T('{version}, {tag} and {package} are replaced.'), c.urls.el)),
    check(T('Replace uploaded files with the same name'), els.replace));
  const workflowField = field(T('Workflow file'), els.workflow, null, c.workflow.el);
  const trigger = h('fieldset', null, h('legend', null, T('Workflow or pipeline')),
    h('div', { class: 'grid3' }, field(T('Project URL'), els.project, T('Derived: the source’s project.'), c.project.el), workflowField, field(T('Branch or tag (ref)'), els.ref, null, c.ref.el)),
    field(T('Inputs or variables (KEY=value per line)'), els.vars, T('{version}, {tag} and {package} are replaced.'), c.vars.el),
    h('div', { class: 'grid3' }, field(T('Token'), els.actToken, T('GitHub: may run workflows. GitLab: a pipeline trigger token.')),
      field(T('…or read from file on the server'), els.actTokenFile, null, c.actTokenFile.el),
      field(T('API URL'), els.actApi, T('Derived from the project URL.'), c.actApi.el)));
  const sync = () => {
    const k = kind();
    const forge = forgeOf(k);
    patternHint.textContent = !forge
      ? T('Searched in the page; the first group (or the group “version”) is a version.')
      : T('Which tags count; the first group is the version. Derived: tags like 1.2.3, v1.2.3 or release-1.2.3.');
    els.pattern.required = !forge;
    apiHint.textContent = forge ? T('Derived from the URL.') : T('Only for GitHub and GitLab.');
    els.url.placeholder = forge === 'gitlab' ? 'https://gitlab.com/group/project' : forge ? 'https://github.com/owner/project' : 'https://example.com/downloads/';
    preField.hidden = !k.endsWith('-release');
    download.hidden = action() !== 'download';
    trigger.hidden = !actionForge();
    workflowField.hidden = action() !== 'github-workflow';
    els.workflow.required = action() === 'github-workflow';
    els.ref.required = !!actionForge();
    els.project.required = !!actionForge() && actionForge() !== forgeOf(kind());
    els.assets.disabled = !k.endsWith('-release');
    els.assetChoice.disabled = els.assets.disabled;
    patternD.sync();
    apiD.sync();
    projectD.sync();
    actApiD.sync();
  };
  const recheck = (x) => { if (x.input.value.trim()) x.run(); };
  els.kind.addEventListener('change', () => { sync(); recheck(c.url); });
  els.action.addEventListener('change', sync);
  els.url.addEventListener('input', sync);
  els.project.addEventListener('input', () => actApiD.sync());
  els.repository.addEventListener('change', () => { syncAssetChoices(); recheck(c.package); });

  const opt = (v) => v.trim() || undefined;
  const build = async () => {
    await checkAll(Object.values(c));
    const s = {
      name: name || els.name.value.trim(),
      repository: els.repository.value,
      package: els.package.value.trim(),
      source: { type: kind(), url: els.url.value.trim() },
    };
    const pattern = forgeOf(kind()) ? patternD.value() : els.pattern.value.trim();
    if (pattern) s.source.pattern = pattern;
    if (apiD.value()) s.source.api_url = apiD.value();
    if (els.token.value) s.source.token = els.token.value;
    else if (opt(els.tokenFile.value)) s.source.token_file = els.tokenFile.value.trim();
    else if (src.token === REDACTED) s.source.token = REDACTED;
    if (els.pre.checked && !preField.hidden) s.source.prereleases = true;
    if (opt(els.schedule.value)) s.schedule = els.schedule.value.trim();
    if (!els.notify.checked) s.notify = false;
    const a = action();
    if (a === 'download') {
      s.action = { type: a };
      if (opt(els.assets.value) && !els.assets.disabled) s.action.assets = els.assets.value.trim();
      if (lines(els.urls.value).length) s.action.urls = lines(els.urls.value);
      if (els.replace.checked) s.action.replace = true;
      if (!s.action.assets && !s.action.urls) { els.assets.disabled ? els.urls.focus() : els.assets.focus(); throw new Error(T('The download needs release assets or URLs.')); }
    } else if (a) {
      s.action = { type: a, ref: els.ref.value.trim() };
      if (a === 'github-workflow') s.action.workflow = els.workflow.value.trim();
      if (projectD.value()) s.action.url = projectD.value();
      const vars = parsePairs(els.vars.value);
      if (Object.keys(vars).length) s.action[a === 'github-workflow' ? 'inputs' : 'variables'] = vars;
      if (actApiD.value()) s.action.api_url = actApiD.value();
      if (els.actToken.value) s.action.token = els.actToken.value;
      else if (opt(els.actTokenFile.value)) s.action.token_file = els.actTokenFile.value.trim();
      else if (act.token === REDACTED && act.type === a) s.action.token = REDACTED;
    }
    return s;
  };
  const form = h('form', { class: 'panel', novalidate: true });
  const [out, buttons] = editActions(form, 'monitor', build, (sp) => go(`#/monitors/${enc(sp.name)}`));
  append(form, [
    h('div', { class: 'grid3' }, field(T('Name'), els.name, T('Letters, digits, -, _ and .'), c.name.el),
      field(T('Repository'), els.repository, T('Where the package is published.')),
      field(T('Package'), els.package, T('Its name in the repository.'), c.package.el)),
    h('fieldset', null, h('legend', null, T('Source')),
      h('div', { class: 'grid2' }, field(T('Kind'), els.kind), field(T('URL'), els.url, T('The project, or the page that lists the versions.'), c.url.el)),
      h('div', { class: 'grid2' }, patternField, field(T('API URL'), els.apiUrl, apiHint, c.apiUrl.el)),
      h('div', { class: 'grid2' }, field(T('Token'), els.token, T('For private projects. Stored encrypted; never shown again.')),
        field(T('…or read from file on the server'), els.tokenFile, null, c.tokenFile.el)),
      preField),
    h('div', { class: 'grid2' }, field(T('Schedule (cron)'), els.schedule, T('Empty: daily at 06:00.'), c.schedule.el), field(T('Action'), els.action)),
    check(T('Report new versions under “Needs attention” (otherwise the action runs at once)'), els.notify),
    download, trigger,
    out, buttons,
  ]);
  syncAssetChoices();
  sync();
  add(el, h('div', { class: 'head' }, title([link('#/monitors', T('Monitors')), name ? link(`#/monitors/${enc(name)}`, name) : null].filter(Boolean), name ? T('Edit') : T('New'), HELP.monitorEdit)), form);
}

// -------------------------------------------------------------- snapshots

async function pageSnapshot(el, id, q) {
  const [{ snapshot: s }, repos] = await Promise.all([api('GET', `/snapshots/${id}`), repositories()]);
  const repo = (repos.find((r) => r.repository.id === s.repository_id) || {}).repository;
  const base = q.get('base');
  const d = await api('GET', `/snapshots/${id}/diff${base ? `?base=${enc(base)}` : ''}`);
  const sum = s.summary || {};
  const files = h('div');
  const showFiles = h('button', {
    type: 'button',
    onclick: async (ev) => {
      const r = await busy(ev.target, () => api('GET', `/snapshots/${id}?files=true`));
      if (!r) return;
      const filter = input({ placeholder: T('filter'), 'aria-label': T('filter files') });
      const body = h('div');
      const draw = () => {
        const f = filter.value.toLowerCase();
        const hits = r.files.filter((x) => x.path.toLowerCase().includes(f));
        fill(body, table([T('Path'), T('Kind'), [T('Size'), 'num']], hits.slice(0, 500).map((x) => h('tr', null, td('mono small', x.path), td('small', x.kind), td('num', fmt.bytes(x.size))))),
          hits.length > 500 ? h('div', { class: 'muted small' }, T('{n} more – refine the filter.', { n: hits.length - 500 })) : null);
      };
      filter.addEventListener('input', draw);
      draw();
      fill(files, panel(T('Files ({n})', { n: r.files.length }), filter, body));
      ev.target.remove();
    },
  }, T('Show files'));
  const pkgRows = (list) => list.map((p) => h('tr', null, td(null, p.name), td('mono small', p.version), td('small', p.arch), td('mono small muted', p.path)));
  add(el, 
    h('div', { class: 'head' }, title([link('#/repositories', T('Repositories')), ...(repo ? [repoLink(repo.name), link(`#/repositories/${enc(repo.name)}?tab=snapshots`, T('Snapshots'))] : [])], `#${id}`, HELP.snapshot), spacer(), showFiles),
    panel(null, kv([
      [T('Created'), fmt.time(s.created_at)],
      [T('Job'), s.job_id ? jobLink(s.job_id) : '–'],
      [T('Packages'), String(sum.packages ?? '?')],
      [T('Files'), `${num(s.file_count)} (${fmt.bytes(s.total_size)})`],
      sum.signature ? [T('Upstream signature'), h('span', { class: 'mono' }, sum.signature)] : null,
      sum.warnings && sum.warnings.length ? [T('Warnings'), sum.warnings.map((w) => h('div', null, w))] : null,
    ])),
    panel(d.base ? T('Changes since snapshot #{id}', { id: d.base }) : T('Contents (no earlier snapshot)'),
      h('div', { class: 'cards' }, card(T('Added'), d.added.length), card(T('Updated'), d.updated.length), card(T('Removed'), d.removed.length),
        card(T('Skipped'), d.skipped.length), card(T('Metadata files changed'), d.other_changed)),
      d.updated.length ? [h('h3', null, T('Updated')), table([T('Package'), T('From'), T('To'), T('Arch')], d.updated.map((u) => h('tr', null,
        td(null, u.name), td('mono small', u.from.join(', ')), td('mono small', u.to.join(', ')), td('small', u.arch))))] : null,
      d.added.length ? [h('h3', null, T('Added')), table([T('Package'), T('Version'), T('Arch'), T('File')], pkgRows(d.added))] : null,
      d.removed.length ? [h('h3', null, T('Removed')), table([T('Package'), T('Version'), T('Arch'), T('File')], pkgRows(d.removed))] : null,
      d.skipped.length ? [h('h3', null, T('Skipped (inaccessible upstream)')), table([T('File'), T('Reason'), ''], d.skipped.map((x) => h('tr', null,
        td('mono small', x.path), td('small', x.reason), td('small muted', x.cached ? T('from skip list') : T('refused')))))] : null),
    files);
}

async function pagePublications(el) {
  const [pubs, repos] = await Promise.all([api('GET', '/publications'), repositories(true)]);
  const names = {};
  repos.forEach((r) => { names[r.repository.id] = r.repository.name; });
  add(el, h('div', { class: 'head' }, title([], T('Publications'), HELP.publications)),
    panel(null, h('p', { class: 'muted small' }, T('Paths on the content listener. “Follows latest” publications move with every sync; pinned ones only by promotion.')),
      publicationsTable(pubs.sort((a, b) => a.path.localeCompare(b.path)), names, false)));
}

// ------------------------------------------------------------------- jobs

async function pageJobs(el, q) {
  const repos = await repositories();
  const repo = select([['', T('all repositories')], ...repos.map((r) => r.repository.name)], q.get('repository') || '', { 'aria-label': T('repository') });
  const st = select([['', T('all states')], ...['queued', 'running', 'succeeded', 'warning', 'failed', 'cancelled'].map((s) => [s, valueLabel(s)])], q.get('state') || '', { 'aria-label': T('state') });
  const apply = () => {
    const p = new URLSearchParams();
    if (repo.value) p.set('repository', repo.value);
    if (st.value) p.set('state', st.value);
    go(`#/jobs${p.toString() ? `?${p}` : ''}`);
  };
  repo.addEventListener('change', apply);
  st.addEventListener('change', apply);
  const body = h('div');
  add(el, h('div', { class: 'head' }, title([], T('Jobs'), HELP.jobs), spacer(), h('div', { class: 'inline' }, repo, st)), body);
  const refresh = async () => {
    const p = new URLSearchParams({ limit: '200' });
    if (q.get('repository')) p.set('repository', q.get('repository'));
    if (q.get('state')) p.set('state', q.get('state'));
    fill(body, panel(null, table(jobHeaders(), jobRows(await api('GET', `/jobs?${p}`)), T('No jobs match.'))));
  };
  await refresh();
  every(5000, refresh);
}

async function pageJob(el, id) {
  const head = h('div');
  const info = h('div');
  const log = h('pre', { class: 'log', id: 'job-log', 'aria-label': T('job log') });
  const drawJob = (j) => {
    const active = j.state === 'queued' || j.state === 'running';
    const cancel = active && can('operator') ? h('button', {
      type: 'button', class: 'danger',
      onclick: async (ev) => {
        if (!await confirmBox(T('Cancel job #{id}?', { id }), T('A running sync stops; no snapshot is created.'), T('Cancel job'))) return;
        if (await busy(ev.target, () => api('POST', `/jobs/${id}/cancel`, {}))) toast(T('Job #{id} cancelled.', { id }));
      },
    }, 'Cancel job') : null;
    fill(head, h('div', { class: 'head' }, title([link('#/jobs', T('Jobs'))], `#${id}`, HELP.jobs), stateBadge(j.state), spacer(), cancel));
    const stats = j.stats && Object.keys(j.stats).length ? j.stats : null;
    fill(info, 
      j.error ? msg('error', j.error) : null,
      panel(null, kv([
        [T('Kind'), valueLabel(j.kind)],
        [T('Repository'), repoLink(j.repository)],
        [T('Requested by'), j.requested_by],
        [T('Created'), fmt.time(j.created_at)],
        [T('Started'), fmt.time(j.started_at)],
        [T('Finished'), fmt.time(j.finished_at)],
        [T('Duration'), jobDuration(j)],
        stats && stats.snapshot_id ? [T('Snapshot'), snapLink(stats.snapshot_id)] : null,
      ]), stats ? h('details', null, h('summary', { class: 'muted' }, T('Statistics')), h('pre', null, JSON.stringify(stats, null, 2))) : null));
  };
  drawJob(await api('GET', `/jobs/${id}`));
  add(el, head, info, panel(T('Log'), log));
  const addLine = (line) => {
    const atEnd = log.scrollTop + log.clientHeight >= log.scrollHeight - 30;
    add(log, `${line}\n`);
    if (atEnd) log.scrollTop = log.scrollHeight;
  };
  const es = new EventSource(`/api/v1/jobs/${id}/events`);
  state.streams.push(es);
  es.addEventListener('log', (ev) => addLine(ev.data));
  es.addEventListener('end', async (ev) => {
    es.close();
    try { drawJob(JSON.parse(ev.data)); } catch { /* keep the old state */ }
    try { drawJob(await api('GET', `/jobs/${id}`)); } catch { /* ignore */ }
  });
  es.onerror = async () => {
    // Session ended or server restarted: fall back to the plain log once.
    es.close();
    if (log.textContent) return;
    try { log.textContent = await api('GET', `/jobs/${id}/log`); } catch { /* shown elsewhere */ }
  };
}

// ------------------------------------------------------------------- keys

async function pageKeys(el) {
  const keys = await api('GET', '/keys');
  const rows = keys.map((k) => h('tr', null,
    td(null, k.name),
    td('mono small', k.fingerprint),
    td('small', k.external_command ? T('external signer') : T('stored')),
    td('small', when(k.created_at)),
    td('actions', h('a', { href: `/api/v1/keys/${enc(k.name)}`, download: `${k.name}.asc`, class: 'button small' }, T('Public key')),
      can('admin') ? [' ', h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(T('Delete key {name}?', { name: k.name }), T('Repositories signed with it can no longer be updated. Clients keep the old public key.'))) return;
          if (await busy(ev.target, () => api('DELETE', `/keys/${enc(k.name)}`)) !== undefined) { toast(T('Key {name} deleted.', { name: k.name })); render(); }
        },
      }, T('Delete'))] : null)));
  add(el, h('div', { class: 'head' }, title([], T('Signing keys'), HELP.keys)),
    panel(null, table([T('Name'), T('Fingerprint'), T('Kind'), T('Created'), ''], rows, T('No signing keys.'))));
  if (can('admin')) {
    const name = input({ required: true, autocomplete: 'off' });
    const uid = input({ required: true, placeholder: 'Example Repo Signing <repo@example.com>' });
    const algo = select([['ed25519', T('Ed25519 (modern)')], ['rsa4096', T('RSA 4096 (works with every client)')]], 'rsa4096');
    const go_ = h('button', { type: 'submit', class: 'primary' }, T('Generate'));
    add(el, panel(T('Generate a key'), h('form', {
      onsubmit: async (ev) => {
        ev.preventDefault();
        const r = await busy(go_, () => api('POST', '/keys', { name: name.value.trim(), uid: uid.value.trim(), algo: algo.value }));
        if (r) { toast(T('Key {name} generated.', { name: r.name })); render(); }
      },
    }, h('div', { class: 'grid3' }, field(T('Name'), name), field(T('User id'), uid), field(T('Algorithm'), algo)), go_)));

    // An existing key, e.g. from `gpg --armor --export-secret-keys ID`.
    const iname = input({ required: true, autocomplete: 'off' });
    const secret = h('textarea', {
      rows: 6, required: true, class: 'mono', spellcheck: 'false', autocomplete: 'off',
      placeholder: '-----BEGIN PGP PRIVATE KEY BLOCK-----',
    });
    const file = h('input', {
      type: 'file', accept: '.asc,.key,.gpg,.pgp,.txt',
      onchange: async () => {
        const f = file.files[0];
        if (!f) return;
        const text = await f.text();
        if (!text.includes('-----BEGIN PGP PRIVATE KEY BLOCK-----')) {
          toast(T('This file is not an ASCII-armored secret key. Export it with: gpg --armor --export-secret-keys KEYID'), 'error');
          file.value = '';
          return;
        }
        secret.value = text;
        if (!iname.value) iname.value = f.name.replace(/\.[^.]*$/, '').replace(/[^A-Za-z0-9._-]/g, '-');
      },
    });
    const pass = input({ type: 'password', autocomplete: 'new-password' });
    const imp = h('button', { type: 'submit', class: 'primary' }, T('Import'));
    add(el, panel(T('Import an existing key'), h('form', {
      onsubmit: async (ev) => {
        ev.preventDefault();
        const body = { name: iname.value.trim(), secret_key: secret.value };
        if (pass.value) body.passphrase = pass.value;
        const r = await busy(imp, () => api('POST', '/keys/import', body));
        if (r) { secret.value = ''; pass.value = ''; toast(T('Key {name} imported.', { name: r.name })); render(); }
      },
    }, h('div', { class: 'grid3' }, field(T('Key name'), iname), field(T('Key file'), file, T('Or paste the key below.')),
      field(T('Passphrase'), pass, T('Only if the key has one. It unlocks the key once and is not stored.'))),
    field(T('Secret key (ASCII-armored)'), secret, T('The key is stored encrypted with the master key. Clients keep trusting it: the fingerprint does not change.')),
    imp)));
  }
}

// ----------------------------------------------------------------- access

function tokenRows(tokens, del) {
  return tokens.map((t) => h('tr', null,
    td(null, t.name),
    td('small', t.owner || T('service')),
    td(null, badge(valueLabel(t.role))),
    td('small', t.repositories ? t.repositories.join(', ') : T('all')),
    td('small', t.created_by),
    td('small', t.last_used ? when(t.last_used) : T('never')),
    td('small', t.expires_at ? fmt.time(t.expires_at) : T('never')),
    td('actions', h('button', {
      type: 'button', class: 'small danger',
      onclick: async (ev) => {
        if (!await confirmBox(T('Revoke token {name}?', { name: t.name }), T('Clients using it are refused from now on.'), T('Revoke'))) return;
        if (await busy(ev.target, () => api('DELETE', del(t))) !== undefined) { toast(T('Token {name} revoked.', { name: t.name })); render(); }
      },
    }, T('Revoke')))));
}
const tokenHeaders = () => [T('Name'), T('Owner'), T('Role'), T('Repositories'), T('Created by'), T('Last used'), T('Expires'), ''];

function tokenForm(path, roles, withRepos) {
  const name = input({ required: true, autocomplete: 'off' });
  const role = select(roles.map((r) => [r, valueLabel(r)]), roles[0]);
  const repos = input({ placeholder: T('all') });
  const expires = input({ placeholder: withRepos ? T('never (e.g. 90d)') : '30d' });
  const submit = h('button', { type: 'submit', class: 'primary' }, T('Create token'));
  return h('form', {
    onsubmit: async (ev) => {
      ev.preventDefault();
      const body = { name: name.value.trim(), role: role.value };
      if (withRepos && words(repos.value).length) body.repositories = words(repos.value);
      if (expires.value.trim()) body.expires_in = expires.value.trim();
      const r = await busy(submit, () => api('POST', path, body));
      if (r) {
        await showSecret(T('Token {name}', { name: r.name }), r.token, T('Copy the token now: it is not shown again. Use it as "Authorization: Bearer <token>".'));
        render();
      }
    },
  }, h('div', { class: withRepos ? 'grid2' : 'grid3' }, field(T('Name'), name), field(T('Role'), role),
    withRepos ? field(T('Limit to repositories'), repos, T('Comma separated')) : null, field(T('Expires after'), expires)), submit);
}

async function pageAccess(el) {
  if (!can('admin')) { add(el, msg('error', T('This page needs the admin role.'))); return; }
  const [tokens, users, sessions] = await Promise.all([api('GET', '/tokens'), api('GET', '/content-users'), api('GET', '/sessions')]);
  const service = tokens.filter((t) => t.kind === 'service');
  const personal = tokens.filter((t) => t.kind !== 'service');
  const cuName = input({ required: true, autocomplete: 'off' });
  const cuPass = input({ type: 'password', required: true, autocomplete: 'new-password', minlength: 8 });
  const cuSubmit = h('button', { type: 'submit', class: 'primary' }, T('Set password'));
  add(el, 
    h('div', { class: 'head' }, title([], T('Access'), HELP.access)),
    panel(T('Service accounts'), h('p', { class: 'muted small' }, T('API tokens for automation (CI, scripts). Each has a role and may be limited to repositories.')),
      table(tokenHeaders(), tokenRows(service, (t) => `/tokens/${t.id}`), T('No service tokens.')),
      h('h3', null, T('New service token')), tokenForm('/tokens', ['viewer', 'operator', 'admin'], true)),
    panel(T('Personal tokens'), h('p', { class: 'muted small' }, T('Created by users for the CLI; they end with the user’s directory account.')),
      table(tokenHeaders(), tokenRows(personal, (t) => `/tokens/${t.id}`), T('No personal tokens.'))),
    panel(T('Content users'), h('p', { class: 'muted small' }, T('HTTP basic-auth users for publications with access rules (package clients, not the UI).')),
      table([T('User'), ''], users.map((u) => h('tr', null, td(null, u), td('actions', h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(T('Delete content user {name}?', { name: u }), T('Package clients using it are refused.'))) return;
          if (await busy(ev.target, () => api('DELETE', `/content-users/${enc(u)}`)) !== undefined) { toast(T('Content user {name} deleted.', { name: u })); render(); }
        },
      }, T('Delete'))))), T('No content users.')),
      h('form', {
        class: 'inline',
        onsubmit: async (ev) => {
          ev.preventDefault();
          const r = await busy(cuSubmit, () => api('PUT', `/content-users/${enc(cuName.value.trim())}`, { password: cuPass.value }));
          if (r !== undefined) { toast(T('Password of {name} set.', { name: cuName.value.trim() })); render(); }
        },
      }, field(T('User'), cuName), field(T('Password (min. 8)'), cuPass), cuSubmit)),
    panel(T('Sessions'), table([T('Principal'), T('Role'), T('Address'), T('Browser'), T('Started'), T('Last seen'), T('Expires'), ''], sessions.map((s) => h('tr', null,
      td(null, s.principal), td(null, badge(valueLabel(s.role))), td('small mono', s.ip || '–'), td('small muted', (s.user_agent || '').slice(0, 60)),
      td('small', when(s.created_at)), td('small', when(s.last_seen)), td('small', fmt.time(s.expires_at)),
      td('actions', h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(T('Log out {name} everywhere?', { name: s.principal }), T('Ends all sessions of this user and revokes their personal tokens.'), T('Log out'))) return;
          const r = await busy(ev.target, () => api('DELETE', `/sessions?principal=${enc(s.principal)}`));
          if (r) { toast(`${Tn(r.sessions, '{n} session ended', '{n} sessions ended')}, ${Tn(r.tokens, '{n} token revoked.', '{n} tokens revoked.')}`); if (s.principal === state.me.principal) { state.me = null; go('#/login'); } else render(); }
        },
      }, T('End sessions'))))), T('No sessions.'))));
}

async function pageAccount(el) {
  const me = state.me;
  add(el, h('div', { class: 'head' }, title([], T('My account'), HELP.account)),
    panel(null, kv([
      [T('Signed in as'), me.principal],
      [T('Via'), me.kind],
      [T('Role'), valueLabel(me.role)],
      [T('Session ends'), me.expires_at ? fmt.time(me.expires_at) : '–'],
    ])));
  if (me.kind !== 'ldap' && me.kind !== 'oidc') return;
  const tokens = await api('GET', '/auth/tokens');
  const roles = ROLES.slice(0, ROLES.indexOf(me.role) + 1).reverse();
  add(el, panel(T('Personal tokens'), h('p', { class: 'muted small' }, T('For the CLI and scripts acting as you. A token never has more than your current role and stops working when your directory account loses it.')),
    table(tokenHeaders(), tokenRows(tokens, (t) => `/auth/tokens/${t.id}`), T('No personal tokens.')),
    h('h3', null, T('New personal token')), tokenForm('/auth/tokens', roles, false)));
}

async function pageAudit(el, q) {
  if (!can('admin')) { add(el, msg('error', T('The audit log needs the admin role.'))); return; }
  const action = input({ value: q.get('action') || '', placeholder: T('action prefix, e.g. root.'), 'aria-label': T('action') });
  const actor = input({ value: q.get('actor') || '', placeholder: T('actor'), 'aria-label': T('actor') });
  const p = new URLSearchParams({ limit: '500' });
  if (q.get('action')) p.set('action', q.get('action'));
  if (q.get('actor')) p.set('actor', q.get('actor'));
  const rows = (await api('GET', `/audit?${p}`)).map((a) => h('tr', null,
    td('small', fmt.time(a.at)),
    td(null, a.actor),
    td(null, h('span', { class: a.action.startsWith('root.') || a.action.endsWith('.failed') ? 'badge bad' : 'badge' }, a.action)),
    td('small', a.target || ''),
    td('small mono', a.source || ''),
    td('small mono muted', a.details && Object.keys(a.details).length ? JSON.stringify(a.details) : '')));
  add(el, h('div', { class: 'head' }, title([], T('Audit log'), HELP.audit), spacer(), h('form', {
    class: 'inline',
    onsubmit: (ev) => {
      ev.preventDefault();
      const n = new URLSearchParams();
      if (action.value.trim()) n.set('action', action.value.trim());
      if (actor.value.trim()) n.set('actor', actor.value.trim());
      go(`#/audit${n.toString() ? `?${n}` : ''}`);
    },
  }, action, actor, h('button', { type: 'submit' }, T('Filter')))),
  panel(null, table([T('Time'), T('Actor'), T('Action'), T('Target'), T('Source'), T('Details')], rows, T('No entries.'))));
}

// ------------------------------------------------------------------- start

window.addEventListener('hashchange', render);
// A link to the page that is shown changes no address, so the browser fires
// no hashchange: show the page again, so that e.g. a heading is scrolled to.
document.addEventListener('click', (ev) => {
  const a = ev.target.closest && ev.target.closest('a[href^="#/"]');
  if (!a || ev.defaultPrevented || ev.button !== 0 || ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || a.target) return;
  if (a.getAttribute('href') === location.hash) { ev.preventDefault(); render(); }
});
render();
