// Rustyrepo web UI: a client of the REST API (/api/v1) using the session
// cookie and the CSRF token from /auth/me. Text reaches the DOM only through
// textContent, never as markup; the server's Content-Security-Policy forbids
// inline scripts and other origins.

import { render as renderMarkdown, headings as docHeadings, plain as plainMarkdown } from './markdown.js';

const ROLES = ['viewer', 'operator', 'admin'];
const state = { me: null, timers: [], streams: [], reposCache: null, os: {}, remoteOs: {}, docs: {} };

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
  ['linux', 'Linux (other)', null],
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
  return h('img', { class: 'os', src: `assets/os/${known ? id : 'generic'}.svg`, alt: '', 'aria-hidden': 'true', title: known ? known[1] : 'Packages' });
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
  return h('a', { class: 'help', href: `#/docs/${chapter}${anchor ? `/${anchor}` : ''}`, target: '_blank', rel: 'noopener', title: 'Documentation', 'aria-label': `Documentation: ${label}` }, '?');
}

/** The headline of a page: the pages above it, its name, the help link. */
function title(crumbs, text, ref) {
  return [h('h1', null, crumbs.map((c) => [c, h('span', { class: 'sep' }, ' / ')]), text), ref ? help(ref) : null];
}
const jobLink = (id) => link(`#/jobs/${id}`, `#${id}`);
const snapLink = (id) => (id ? link(`#/snapshots/${id}`, `#${id}`) : '–');
const badge = (text, cls = '') => h('span', { class: `badge ${cls}` }, text);
const stateBadge = (s) => h('span', { class: `badge state-${s}` }, s);
const panel = (title, ...body) => h('section', { class: 'panel' }, title ? h('h2', null, title) : null, ...body);
const msg = (kind, ...text) => h('div', { class: `msg ${kind}`, role: kind === 'error' ? 'alert' : 'status' }, ...text);
const empty = (text) => h('div', { class: 'empty' }, text);
const spacer = () => h('div', { class: 'spacer' });

function table(headers, rows, emptyText = 'Nothing here yet.') {
  if (!rows.length) return empty(emptyText);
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
  const entry = input({ id, list: `${id}-list`, autocomplete: 'off', placeholder: 'choose or type' });
  let current = [...values];
  const pick = { input: entry, options };
  const draw = () => {
    fill(chips, current.map((v) => h('span', { class: 'chip' }, v, h('button', {
      type: 'button', 'aria-label': `remove ${v}`, onclick: () => { current = current.filter((x) => x !== v); draw(); },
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

// ------------------------------------------------------------- formatting

const fmt = {
  time(t) {
    if (!t) return '–';
    return new Date(t * 1000).toLocaleString(undefined, {
      year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit',
    });
  },
  ago(t) {
    if (!t) return 'never';
    const s = Math.round(Date.now() / 1000 - t);
    if (s < 0) return `in ${fmt.dur(-s)}`;
    if (s < 45) return 'just now';
    return `${fmt.dur(s)} ago`;
  },
  dur(s) {
    if (s === null || s === undefined) return '–';
    s = Math.round(s);
    if (s < 60) return `${s} s`;
    if (s < 3600) return `${Math.round(s / 60)} min`;
    if (s < 86400) return `${(s / 3600).toFixed(1).replace(/\.0$/, '')} h`;
    return `${(s / 86400).toFixed(1).replace(/\.0$/, '')} d`;
  },
  bytes(n) {
    if (n === null || n === undefined) return '–';
    const u = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
    let i = 0;
    let v = Number(n);
    while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
    return i === 0 ? `${v} B` : `${v.toFixed(1)} ${u[i]}`;
  },
};
const plural = (n, word) => (n === undefined || n === null ? `? ${word}s` : `${n} ${word}${n === 1 ? '' : 's'}`);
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
    throw new ApiError(401, 'Your session has ended. Please log in again.');
  }
  const ct = r.headers.get('content-type') || '';
  const data = r.status === 204 ? null : ct.includes('json') ? await r.json() : await r.text();
  if (!r.ok) {
    let text = (data && data.error) || (typeof data === 'string' && data) || r.statusText;
    const retry = r.headers.get('retry-after');
    if (r.status === 429 && retry) text += ` (try again in ${fmt.dur(Number(retry))})`;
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
const THEMES = [['fancy', 'Fancy'], ['bright', 'Boring bright'], ['dark', 'Boring dark']];

function themeSelect() {
  const current = document.documentElement.dataset.theme || 'fancy';
  return select(THEMES, current, {
    class: 'theme',
    'aria-label': 'Colour scheme',
    title: 'Colour scheme',
    onchange: (ev) => {
      const t = THEMES.some(([k]) => k === ev.target.value) ? ev.target.value : 'fancy';
      document.documentElement.dataset.theme = t;
      try { localStorage.setItem('rr-theme', t); } catch { /* private mode: lasts until reload */ }
    },
  });
}

/** Credit the licence of the background photo asks for (fancy scheme only, see app.css). */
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
    part(null, outLink('https://github.com/joernott/rustyrepo', 'Rustyrepo on GitHub'), ' (BSD-3-Clause)'),
    part(null, 'Written in ', outLink('https://www.rust-lang.org', 'Rust'), ' with ', outLink('https://claude.com/claude-code', 'Claude'), ' (Anthropic)'),
    part(null, 'Font “Alte DIN 1451 Mittelschrift” by ', outLink('https://www.peter-wiegel.de', 'Peter Wiegel'), ' (', h('a', { href: '/ui/assets/OFL.txt', target: '_blank', rel: 'noopener' }, 'SIL Open Font License'), ')'),
    part('fancy-only', 'Rust texture ', outLink('https://www.magnific.com', 'designed by ArthurHidden - Magnific.com')),
    part(null, 'Logos of operating systems are trademarks of their owners'));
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

const confirmBox = (title, text, ok = 'Delete') =>
  dialog(title, h('p', null, text), [['Cancel', false], [ok, true, ok === 'Delete' ? 'primary danger' : 'primary']]);

function showSecret(title, secret, note) {
  const field = h('input', { value: secret, readonly: true, class: 'mono', 'aria-label': 'secret' });
  const copy = h('button', {
    type: 'button',
    onclick: async () => {
      field.select();
      try { await navigator.clipboard.writeText(secret); copy.textContent = 'Copied'; } catch { document.execCommand('copy'); }
    },
  }, 'Copy');
  return dialog(title, h('div', null, h('p', null, note), h('div', { class: 'inline' }, field, copy)), [['Done', true, 'primary']]);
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
  if (r && r.job) toast(`${what}: job #${r.job} started.`, 'ok', jobLink(r.job));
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
  if (!found) { add(content, msg('error', 'Page not found. '), link('#/', 'Go to the dashboard')); return; }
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
    ['#/', 'Dashboard', (p) => p === '/'],
    ['#/repositories', 'Repositories'],
    ['#/remotes', 'Remotes'],
    ['#/publications', 'Publications'],
    ['#/jobs', 'Jobs'],
    ['#/keys', 'Signing keys'],
    can('operator') ? ['#/storage', 'Storage'] : null,
  ].filter(Boolean);
  const admin = [['#/access', 'Access'], ['#/audit', 'Audit log']];
  const navLink = ([href, label, match]) => {
    const p = href.slice(1);
    const active = match ? match(path) : path === p || path.startsWith(`${p}/`) || (p === '/repositories' && path.startsWith('/snapshots'));
    return h('a', { href, class: active ? 'active' : '' }, label);
  };
  const logout = h('button', { type: 'button', class: 'small', onclick: () => doLogout(logout) }, 'Log out');
  return h('div', { class: 'page' },
    h('header', { class: 'top' },
      h('a', { class: 'brand', href: '#/' }, h('img', { src: 'logo.svg', alt: '' }), h('span', null, 'Rustyrepo')),
      spacer(),
      h('span', { class: 'who' }, me.kind === 'root' ? null : link('#/account', h('b', null, me.principal)),
        me.kind === 'root' ? h('b', null, 'root') : null, ' · ', me.role),
      themeSelect(),
      logout),
    h('div', { class: 'shell' },
      h('nav', { class: 'side', 'aria-label': 'Main' },
        items.map(navLink),
        can('admin') ? [h('div', { class: 'group' }, 'Administration'), admin.map(navLink)] : null,
        h('div', { class: 'group' }, 'Help'), navLink(['#/docs', 'Documentation'])),
      content),
    credit(),
    // Notices that stay while pages change: a bar at the bottom of the window.
    h('div', { class: 'notices' },
      me.break_glass ? h('div', { class: 'banner', role: 'alert' }, 'Break-glass login as root: every action is audited. Log out when done.') : null));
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
      `Log in with ${p.oidc.display_name || 'single sign-on'}`));
  }
  if (p.ldap) parts.push(passwordForm(null, error, 'Log in'));
  if (p.root) {
    const form = passwordForm('root', error, 'Log in as root');
    parts.push(h('details', { class: 'small' }, h('summary', { class: 'muted' }, 'Break-glass account (root)'), form));
  }
  if (!parts.length) parts.push(msg('warn', 'No login method is available from your network.'));
  const joined = [];
  parts.forEach((x, i) => {
    if (i > 0 && !(x.tagName === 'DETAILS')) joined.push(h('div', { class: 'or' }, 'or'));
    joined.push(x);
  });
  add(box, panel(null, brand, h('h1', { class: 'sr-only' }, 'Log in'), error, joined));
  const theme = themeSelect();
  theme.id = 'login-theme';
  add(el, box, h('div', { class: 'login-foot' }, h('label', { for: theme.id }, 'Colour scheme'), theme), credit());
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
  }, fixedUser ? null : field('User name', user), field(fixedUser ? 'Root password' : 'Password', pass), submit);
}

// ---------------------------------------------------------- documentation
// docs/README.md and docs/<guide>/NN.Title.md, compiled into the program.
// Pages: #/docs, #/docs/<guide> (00.Overview.md), #/docs/<guide>/<chapter>
// and #/docs/<guide>/<chapter>/<heading>.

const DOCS = [
  ['admin-guide', 'Administration guide', 'Installation, configuration, daily operations, troubleshooting.'],
  ['vendor-repositories', 'Vendor repositories', 'Mirroring repositories that need a login or give partial access.'],
  ['auth', 'Authentication', 'Roles, the root account, LDAP, OIDC, API tokens.'],
  ['security', 'Security', 'Threat model, TLS, keys, hardening.'],
  ['migration', 'Migration', 'Coming from reposync, createrepo_c, debmirror, apt-mirror or rsync.'],
  ['api', 'REST API', 'Endpoints, authentication, examples.'],
];
const NAV_LINE = /^\[↑ Overview\]\(.*$/;

/** [{ path, title }] of all documents, in reading order. */
async function docIndex() {
  if (!state.docIndex) {
    const r = await fetch('docs/index.json', { credentials: 'same-origin' });
    if (!r.ok) throw new Error(`The documentation could not be loaded (${r.status}).`);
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
    if (!r.ok) throw new Error(`The document ${path} could not be loaded (${r.status}).`);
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
  return h('nav', { class: 'doc-nav', 'aria-label': 'Chapters' },
    h('a', { class: 'button small', href: `#/docs/${guide}`, rel: 'up' }, '↑ Overview'),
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
    add(el, h('div', { class: 'head' }, title([], 'Documentation')),
      h('p', { class: 'muted' }, 'The documentation that was shipped with this version of the program.'),
      DOCS.map(([n, label, about]) => h('section', { class: 'guide' },
        h('h2', { class: 'plate' }, link(`#/docs/${n}`, label)),
        panel(null, h('p', { class: 'muted small' }, about),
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
  const crumbs = [link('#/docs', 'Documentation')];
  if (i >= 0) crumbs.push(link(`#/docs/${guide}`, doc[1]));
  add(el, h('div', { class: 'head' }, title(crumbs, i >= 0 ? chapters[i].title : doc[1])),
    h('nav', { class: 'tabs' }, DOCS.map(([n, label]) => h('a', { href: `#/docs/${n}`, class: n === guide ? 'active' : '' }, label))),
    i >= 0 ? docNav(guide, chapters, i) : null,
    sections.length > 1 ? h('details', { class: 'panel', open: !anchor }, h('summary', null, 'Contents'),
      h('ul', { class: 'toc' }, sections.map((x) => h('li', null, link(docRoute(path, x.slug), x.text))))) : null,
    body,
    i >= 0 ? docNav(guide, chapters, i) : null);
  if (chapter && chapter !== '00.Overview' && i < 0) add(body, msg('warn', `This guide has no chapter “${chapter}”.`));
  const target = anchor && document.getElementById(`doc-${anchor}`);
  if (target) target.scrollIntoView();
  else if (anchor) add(body, msg('warn', `This chapter has no section “${anchor}”.`));
  else window.scrollTo(0, 0);
}

// -------------------------------------------------------------- dashboard

function repoRows(repos) {
  return repos.map(({ repository: r, latest_snapshot: s, last_job: j }) => {
    const sync = can('operator') && h('button', {
      type: 'button', class: 'small', onclick: (ev) => startJob(ev.target, `/repositories/${enc(r.name)}/sync`, {}, `Sync ${r.name}`),
    }, 'Sync');
    return h('tr', null,
      td(null, repoLink(r.name)),
      td(null, r.format),
      td(null, (r.spec || {}).strategy || r.strategy),
      td(null, j ? [stateBadge(j.state), ' ', h('span', { class: 'muted small' }, j.kind, ' ', when(j.finished_at || j.created_at))] : h('span', { class: 'muted' }, 'never')),
      td(null, s ? [snapLink(s.id), h('span', { class: 'muted small' }, ` · ${plural(s.summary.packages, 'package')} · `, when(s.created_at))] : '–'),
      td('mono small', r.spec.schedule || ''),
      td('actions', sync));
  });
}

const repoHeaders = ['Repository', 'Type', 'Strategy', 'Last job', 'Latest snapshot', 'Schedule', ''];

function jobRows(jobs) {
  return jobs.map((j) => h('tr', null,
    td(null, jobLink(j.id)),
    td(null, j.kind),
    td(null, repoLink(j.repository)),
    td(null, stateBadge(j.state)),
    td('small', j.requested_by),
    td('small', when(j.created_at)),
    td('num small', jobDuration(j)),
    td('small muted', j.error ? j.error.slice(0, 160) : '')));
}
const jobHeaders = ['Job', 'Kind', 'Repository', 'State', 'Requested by', 'Created', ['Duration', 'num'], ''];

async function pageDashboard(el) {
  const maint = can('operator') ? [
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/verify', {}, 'Verify pool') }, 'Verify pool'),
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/gc', {}, 'Garbage collection') }, 'Collect garbage'),
  ] : null;
  const body = h('div');
  add(el, h('div', { class: 'head' }, title([], 'Dashboard', HELP.dashboard), spacer(), maint), body);
  const refresh = async () => {
    const [st, repos, jobs] = await Promise.all([api('GET', '/status'), repositories(true), api('GET', '/jobs?limit=10')]);
    const disk = st.disk;
    const usedPct = disk && disk.total_bytes ? Math.round(100 * (1 - disk.free_bytes / disk.total_bytes)) : null;
    fill(body, 
      st.warnings && st.warnings.length ? panel('Needs attention', h('ul', { class: 'warnings' }, st.warnings.map((w) => h('li', null,
        badge(w.kind.replace(/_/g, ' '), ['root_login', 'job_failed', 'verify_failed'].includes(w.kind) ? 'bad' : 'warn'), ' ', w.message, ' ',
        w.job ? jobLink(w.job) : null, w.remote ? link(`#/remotes/${enc(w.remote)}`, 'skip report') : null,
        w.kind === 'root_login' && can('admin') ? link('#/audit?action=root.', 'audit log') : null)))) : null,
      h('div', { class: 'cards' },
        card('Repositories', st.repositories),
        card('Jobs running', Array.isArray(st.jobs_running) ? st.jobs_running.length : st.jobs_running, `${st.jobs_queued} queued`),
        disk ? card('Disk free', fmt.bytes(disk.free_bytes), `of ${fmt.bytes(disk.total_bytes)}`,
          h('div', { class: `meter ${usedPct > 90 ? 'bad' : ''}`, title: `${usedPct}% used` }, h('div', { style: `width:${usedPct}%` }))) : null,
        card('Version', st.version, `up ${fmt.dur(st.uptime_seconds)}`)),
      panel('Repositories', table(repoHeaders, repoRows(repos), 'No repositories yet.')),
      panel('Recent jobs', table(jobHeaders, jobRows(jobs), 'No jobs yet.')));
  };
  await refresh();
  every(5000, refresh);
}

// ---------------------------------------------------------------- storage

async function pageStorage(el) {
  if (!can('operator')) { add(el, msg('error', 'This page needs the operator role.')); return; }
  const body = h('div');
  const load = async (button) => {
    const u = await busy(button, () => api('GET', '/maintenance/usage'));
    if (!u) return;
    const rows = u.repositories.map((r) => h('tr', null,
      td(null, link(`#/repositories/${enc(r.name)}`, r.name)), td('num', String(r.snapshots)), td('num', String(r.blobs)),
      td('num', fmt.bytes(r.bytes)), td('num', fmt.bytes(r.exclusive_bytes))));
    fill(body,
      h('div', { class: 'cards' },
        card('Pool', fmt.bytes(u.pool.bytes), plural(u.pool.blobs, 'file')),
        card('Referenced', fmt.bytes(u.referenced.bytes), plural(u.referenced.blobs, 'file')),
        card('Unreferenced', fmt.bytes(u.unreferenced.bytes), `${plural(u.unreferenced.blobs, 'file')}, freed by garbage collection`),
        u.disk ? card('Disk free', fmt.bytes(u.disk.free_bytes), `of ${fmt.bytes(u.disk.total_bytes)}`) : null),
      panel('Repositories', h('p', { class: 'muted small' },
        'Files referenced by all snapshots and uploads of a repository. "Only here" is what no other repository shares: roughly what deleting it would free.'),
      table(['Repository', ['Snapshots', 'num'], ['Files', 'num'], ['Size', 'num'], ['Only here', 'num']], rows, 'No repositories yet.')));
  };
  const reload = h('button', { type: 'button', onclick: (ev) => load(ev.target) }, 'Refresh');
  add(el, h('div', { class: 'head' }, title([], 'Storage', HELP.storage), spacer(),
    reload,
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/verify', {}, 'Verify pool') }, 'Verify pool'),
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/gc', { dry_run: true }, 'Garbage collection dry run') }, 'Dry run'),
    h('button', { type: 'button', onclick: (ev) => startJob(ev.target, '/maintenance/gc', {}, 'Garbage collection') }, 'Collect garbage')),
  h('p', { class: 'muted small' }, 'Garbage collection removes files no snapshot or upload refers to (after one hour), unused publication trees, stale temporary files and old jobs. The dry run only reports; its job shows the numbers.'),
  body);
  await load(reload);
}

function card(label, value, sub, extra) {
  return h('div', { class: 'card' }, h('div', { class: 'label' }, label), h('div', { class: 'value' }, String(value)),
    sub ? h('div', { class: 'sub' }, sub) : null, extra);
}

// ----------------------------------------------------------- repositories

async function pageRepositories(el) {
  const body = h('div');
  add(el, h('div', { class: 'head' }, title([], 'Repositories', HELP.repositories), spacer(),
    can('admin') ? link('#/repositories/new', h('span', { class: 'button primary' }, 'New repository')) : null), body);
  const refresh = async () => {
    fill(body, panel(null, table(repoHeaders, repoRows(await repositories(true)), 'No repositories yet.')));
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
  const tabs = [['overview', 'Overview'], ['snapshots', 'Snapshots'], uploads ? ['uploads', 'Uploads'] : null, ['deps', 'Dependencies'], ['jobs', 'Jobs']].filter(Boolean);
  const actions = [];
  if (can('operator')) {
    actions.push(h('button', { type: 'button', class: 'primary', onclick: (ev) => startJob(ev.target, `/repositories/${enc(name)}/sync`, {}, `Sync ${name}`) }, 'Sync now'));
    actions.push(h('button', { type: 'button', onclick: (ev) => startJob(ev.target, `/repositories/${enc(name)}/sync`, { force: true }, `Forced sync of ${name}`) }, 'Force sync'));
  }
  if (can('admin')) {
    actions.push(link(`#/repositories/${enc(name)}/edit`, h('span', { class: 'button' }, 'Edit')));
    actions.push(h('button', {
      type: 'button', class: 'danger',
      onclick: async (ev) => {
        if (!await confirmBox(`Delete ${name}?`, 'The repository, its snapshots and its publications are removed. Clients using it stop working.')) return;
        if (await busy(ev.target, () => api('DELETE', `/repositories/${enc(name)}`)) !== undefined) {
          toast(`Repository ${name} deleted.`);
          go('#/repositories');
        }
      },
    }, 'Delete'));
  }
  const body = h('div');
  add(el, 
    h('div', { class: 'head' }, title([link('#/repositories', 'Repositories')], [osIcon(state.os[name]), name], HELP.repository), badge(row.format || spec.type || ''), badge(spec.strategy || 'mirror'), spacer(), actions),
    h('nav', { class: 'tabs' }, tabs.map(([k, label]) => h('a', { href: `#/repositories/${enc(name)}?tab=${k}`, class: k === tab ? 'active' : '' }, label))),
    body);
  if (tab === 'snapshots') await repoSnapshots(body, name, detail);
  else if (tab === 'uploads' && uploads) await repoUploads(body, name);
  else if (tab === 'deps') repoDeps(body, name, row, all);
  else if (tab === 'jobs') {
    const refresh = async () => fill(body, panel(null, table(jobHeaders, jobRows(await api('GET', `/jobs?repository=${enc(name)}&limit=50`)), 'No jobs yet.')));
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
    const with_ = r.lookaside.length ? ` with ${r.lookaside.map((l) => `${l.repository} (#${l.snapshot})`).join(', ')}` : '';
    const rows = r.unresolved.map((u) => h('tr', null, td('mono', u.package), td('mono small', u.missing.map((m) => h('div', null, m)))));
    fill(result,
      msg(r.unresolved.length ? 'warn' : 'ok', `Snapshot #${r.snapshot}${with_}: checked ${plural(r.checked, 'package')}, `,
        r.unresolved.length ? `${plural(r.unresolved.length, 'package')} with unresolved dependencies.` : 'every dependency is satisfied.'),
      r.unresolved.length ? table(['Package', 'Requires, but nothing provides'], rows) : null);
  };
  const button = h('button', { type: 'button', class: 'primary', onclick: (ev) => run(ev.target) }, 'Check dependencies');
  add(body, panel(null,
    h('p', { class: 'muted small' }, 'Finds requirements of the packages in the latest snapshot that neither this repository nor the selected lookaside repositories satisfy, e.g. the distribution a vendor repository builds on. Conflicts are not checked.'),
    boxes.length ? h('fieldset', null, h('legend', null, 'Lookaside repositories'), h('div', { class: 'inline' }, boxes.map(([n, b]) => check(n, b)))) : null,
    h('div', { class: 'inline' }, check('Only the newest version of each package', newest), spacer(), button)),
  result);
}

function filtersText(f) {
  if (!f) return 'none';
  const parts = [];
  if (f.architectures) parts.push(`architectures ${f.architectures.join(', ')}`);
  if (f.include) parts.push(`include ${f.include.join(', ')}`);
  if (f.exclude) parts.push(`exclude ${f.exclude.join(', ')}`);
  if (f.keep_newest) parts.push(`newest ${f.keep_newest} versions`);
  if (f.newer_than) parts.push(`built after ${f.newer_than}`);
  if (f.older_than) parts.push(`built before ${f.older_than}`);
  return parts.join('; ') || 'none';
}

function repoOverview(body, name, spec, detail) {
  const latest = detail.latest_snapshot;
  add(body, 
    panel('Configuration', kv([
      ['Remotes', spec.remotes && spec.remotes.length ? spec.remotes.map((r, i) => [i ? ', ' : '', link(`#/remotes/${enc(r)}`, r)]) : 'none'],
      ['Uploads', spec.strategy === 'hosted' || (spec.sources || []).includes('upload') ? 'allowed' : 'no'],
      ['Strategy', spec.strategy || 'mirror'],
      spec.resign ? ['Re-signed', 'yes'] : null,
      ['Signing key', spec.signing_key || 'none (upstream signature)'],
      ['Schedule', spec.schedule ? h('span', { class: 'mono' }, spec.schedule) : 'manual'],
      ['Keep snapshots', spec.retention && spec.retention.snapshots ? String(spec.retention.snapshots) : 'all'],
      ['Filters', filtersText(spec.filters)],
      ['Latest snapshot', latest ? [snapLink(latest.id), ` · ${plural(latest.summary.packages, 'package')} · `, when(latest.created_at)] : 'none'],
    ])),
    panel('Publications', publicationsTable(detail.publications, { [detail.publications[0] ? detail.publications[0].repository_id : 0]: name }, true)));
}

function publicationsTable(pubs, names, inRepo) {
  const rows = pubs.map((p) => {
    const actions = [];
    if (!p.follow_latest && can('operator')) actions.push(promoteControl(p, names[p.repository_id]));
    if (can('admin')) {
      actions.push(h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(`Unpublish ${p.path}?`, 'Clients get 404 for this path until it is published again (apply the repository configuration).', 'Unpublish')) return;
          if (await busy(ev.target, () => api('DELETE', `/publications/${pubPath(p.path)}`)) !== undefined) { toast(`${p.path} unpublished.`); render(); }
        },
      }, 'Unpublish'));
    }
    return h('tr', null,
      td('mono', p.path),
      inRepo ? null : td(null, repoLink(names[p.repository_id])),
      td(null, p.follow_latest ? badge('follows latest', 'info') : badge('pinned')),
      td(null, snapLink(p.snapshot_id)),
      td('small', p.published_at ? when(p.published_at) : 'not yet'),
      td('actions', actions));
  });
  const headers = inRepo ? ['Path', 'Mode', 'Snapshot', 'Published', ''] : ['Path', 'Repository', 'Mode', 'Snapshot', 'Published', ''];
  return table(headers, rows, 'Not published.');
}

function promoteControl(p, repo) {
  const sel = select([['', 'promote snapshot…']], '', { 'aria-label': `snapshot for ${p.path}`, class: 'small' });
  sel.style.width = 'auto';
  let loaded = false;
  const load = async () => {
    if (loaded || !repo) return;
    loaded = true;
    const snaps = await api('GET', `/repositories/${enc(repo)}/snapshots`);
    snaps.sort((a, b) => b.id - a.id).forEach((s) => {
      if (s.id !== p.snapshot_id) add(sel, h('option', { value: String(s.id) }, `#${s.id} · ${fmt.time(s.created_at)} · ${plural(s.summary.packages, 'package')}`));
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
      if (r) { toast(`${p.path} now serves snapshot #${r.snapshot}.`); render(); }
    },
  }, 'Promote');
  return h('span', null, sel, ' ', button, ' ');
}

async function repoSnapshots(body, name, detail) {
  const snaps = (await api('GET', `/repositories/${enc(name)}/snapshots`)).sort((a, b) => b.id - a.id);
  const published = {};
  detail.publications.forEach((p) => { if (p.snapshot_id) (published[p.snapshot_id] = published[p.snapshot_id] || []).push(p.path); });
  const opts = snaps.map((s) => [String(s.id), `#${s.id} · ${fmt.time(s.created_at)}`]);
  const base = select(opts, opts[1] ? opts[1][0] : '', { 'aria-label': 'base snapshot' });
  const target = select(opts, opts[0] ? opts[0][0] : '', { 'aria-label': 'target snapshot' });
  const compare = snaps.length > 1 ? panel('Compare', h('form', {
    class: 'inline',
    onsubmit: (ev) => { ev.preventDefault(); go(`#/snapshots/${target.value}?base=${base.value}`); },
  }, field('From', base), field('To', target), h('button', { type: 'submit' }, 'Show differences'))) : null;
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
      link(`#/snapshots/${s.id}`, 'changes'),
      can('admin') && !published[s.id] ? [' ', h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(`Delete snapshot #${s.id}?`, 'Its files stay in the pool until garbage collection.')) return;
          if (await busy(ev.target, () => api('DELETE', `/snapshots/${s.id}`)) !== undefined) { toast(`Snapshot #${s.id} deleted.`); render(); }
        },
      }, 'Delete')] : null)));
  add(body, compare, panel(null, table(['Snapshot', 'Created', ['Packages', 'num'], ['Files', 'num'], ['Size', 'num'], ['Skipped', 'num'], 'Job', 'Published as', ''], rows, 'No snapshots yet: sync the repository.')));
}

async function repoUploads(body, name) {
  const list = h('div');
  const replace = h('input', { type: 'checkbox' });
  const picker = h('input', { type: 'file', multiple: true, accept: '.rpm,.deb', class: 'sr-only', id: 'upload-files' });
  const zone = h('div', { class: 'dropzone', tabindex: '0', role: 'button', 'aria-label': 'Upload packages' }, 'Drop .rpm or .deb files here, or click to choose');
  const send = async (files) => {
    if (!files.length) return;
    const fd = new FormData();
    for (const f of files) fd.append('file', f, f.name);
    zone.textContent = `Uploading ${files.length} file(s)…`;
    const r = await busy(null, () => api('POST', `/repositories/${enc(name)}/uploads${replace.checked ? '?replace=true' : ''}`, fd));
    zone.textContent = 'Drop .rpm or .deb files here, or click to choose';
    if (r && r.job) { toast(`Upload: job #${r.job} started.`, 'ok', jobLink(r.job)); go(`#/jobs/${r.job}`); }
  };
  zone.addEventListener('click', () => picker.click());
  zone.addEventListener('keydown', (ev) => { if (ev.key === 'Enter' || ev.key === ' ') { ev.preventDefault(); picker.click(); } });
  zone.addEventListener('dragover', (ev) => { ev.preventDefault(); zone.classList.add('over'); });
  zone.addEventListener('dragleave', () => zone.classList.remove('over'));
  zone.addEventListener('drop', (ev) => { ev.preventDefault(); zone.classList.remove('over'); send([...ev.dataTransfer.files]); });
  picker.addEventListener('change', () => send([...picker.files]));
  if (can('operator')) add(body, panel('Upload packages', zone, picker, check('Replace packages with the same file name but different content', replace)));

  const uploads = await api('GET', `/repositories/${enc(name)}/uploads`);
  const boxes = [];
  const rows = uploads.map((u) => {
    const cb = h('input', { type: 'checkbox', value: u.path, 'aria-label': `select ${u.path}` });
    boxes.push(cb);
    return h('tr', null, can('operator') ? td(null, cb) : null, td('mono small', u.path), td(null, u.nevra), td('num', fmt.bytes(u.size)), td('small', when(u.uploaded_at)), td('small', u.uploaded_by));
  });
  const remove = can('operator') && uploads.length ? h('button', {
    type: 'button', class: 'danger',
    onclick: async (ev) => {
      const paths = boxes.filter((b) => b.checked).map((b) => b.value);
      if (!paths.length) { toast('Select packages first.', 'warn'); return; }
      if (!await confirmBox(`Remove ${paths.length} package(s)?`, 'A new snapshot without them is created.', 'Remove')) return;
      const r = await startJob(ev.target, `/repositories/${enc(name)}/uploads/remove`, { patterns: paths }, 'Remove packages');
      if (r && r.job) go(`#/jobs/${r.job}`);
    },
  }, 'Remove selected') : null;
  add(list, table([can('operator') ? '' : null, 'File', 'Package', ['Size', 'num'], 'Uploaded', 'By'].filter((x) => x !== null), rows, 'No uploaded packages.'));
  add(body, panel('Uploaded packages', list, remove ? h('div', { class: 'buttons' }, remove) : null));
}

// ---------------------------------------------------- repository editing

const REPO_FORM_KEYS = ['name', 'type', 'os', 'remotes', 'sources', 'strategy', 'resign', 'signing_key', 'schedule', 'retention', 'filters', 'publications'];
const REMOTE_FORM_KEYS = ['name', 'type', 'url', 'mirrors', 'auth', 'gpg_keys', 'on_inaccessible', 'max_inaccessible', 'recheck_inaccessible', 'suites', 'components', 'architectures', 'sources'];

function advancedArea(spec, managed) {
  const rest = {};
  for (const [k, v] of Object.entries(spec || {})) if (!managed.includes(k)) rest[k] = v;
  return h('textarea', { rows: 4, 'aria-label': 'advanced settings', spellcheck: 'false', value: Object.keys(rest).length ? JSON.stringify(rest, null, 2) : '' });
}

function parseAdvanced(area) {
  const t = area.value.trim();
  if (!t) return {};
  const v = JSON.parse(t);
  if (typeof v !== 'object' || Array.isArray(v) || v === null) throw new Error('Advanced settings must be a JSON object.');
  return v;
}

/** Sends one remote or repository through /apply; dry runs show the changes. */
async function applySpec(kind, spec, dryRun) {
  const body = kind === 'remote' ? { remote: [spec] } : { repository: [spec] };
  const r = await api('POST', `/apply${dryRun ? '?dry_run=true' : ''}`, body);
  if (r.config_warning) toast(r.config_warning, 'warn');
  return r.changes.filter((c) => c.action !== 'unchanged');
}

function changesText(changes) {
  return changes.length ? changes.map((c) => `${c.action} ${c.kind} ${c.name}`).join(', ') : 'no changes';
}

function editActions(form, kind, build, after) {
  const out = h('div');
  const preview = h('button', {
    type: 'button',
    onclick: async () => {
      fill(out);
      try {
        add(out, msg('ok', `Preview: ${changesText(await applySpec(kind, build(), true))}.`));
      } catch (e) { add(out, msg('error', e.message)); }
    },
  }, 'Preview');
  const save = h('button', { type: 'submit', class: 'primary' }, 'Save');
  form.addEventListener('submit', async (ev) => {
    ev.preventDefault();
    fill(out);
    save.disabled = true;
    try {
      const spec = build();
      const changes = await applySpec(kind, spec, false);
      state.reposCache = null;
      toast(`Saved: ${changesText(changes)}.`);
      after(spec);
    } catch (e) {
      add(out, msg('error', e.message));
    } finally { save.disabled = false; }
  });
  return [out, h('div', null, save, preview)];
}

async function pageRepoEdit(el, name) {
  if (!can('admin')) { add(el, msg('error', 'Editing repositories needs the admin role.')); return; }
  const [detail, remotes, keys] = await Promise.all([
    name ? api('GET', `/repositories/${enc(name)}`) : Promise.resolve(null),
    api('GET', '/remotes'),
    api('GET', '/keys'),
  ]);
  const spec = detail ? detail.spec : {};
  const f = spec.filters || {};
  const remoteType = (n) => (remotes.find((r) => r.name === n) || {}).type;
  const STRATEGIES = {
    mirror: 'mirror – copy upstream as it is',
    prune: 'prune – leave out inaccessible or filtered packages, sign again',
    rebuild: 'rebuild – generate the metadata (filters, several sources, uploads)',
    hosted: 'hosted – uploaded packages only',
  };
  const els = {
    name: input({ value: spec.name || '', required: true, disabled: !!name, pattern: '[A-Za-z0-9_.\\-]+', autocomplete: 'off' }),
    remote: select([['', 'none – uploaded packages only'], ...remotes.map((r) => [r.name, `${r.name} (${r.type})`])], (spec.remotes || [])[0] || ''),
    type: select(['rpm', 'deb'], spec.type || remoteType((spec.remotes || [])[0]) || (detail && detail.format) || 'rpm'),
    os: select([['', 'detect from names and URLs'], ...OS.map(([id, label]) => [id, label])], spec.os || ''),
    strategy: h('select'),
    uploads: h('input', { type: 'checkbox', checked: (spec.sources || []).includes('upload') }),
    resign: h('input', { type: 'checkbox', checked: !!spec.resign }),
    key: select([['', 'none'], ...keys.map((k) => k.name)], spec.signing_key || ''),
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
      td(null, input({ value: p.path || '', placeholder: pubExample(), class: 'mono', 'aria-label': 'publication path' })),
      td(null, h('input', { type: 'checkbox', checked: p.follow === 'latest' || (!p.path && true), 'aria-label': 'follow latest' })),
      td(null, input({ value: ((p.access || {}).allow || []).join(', '), placeholder: 'any address', 'aria-label': 'allowed networks' })),
      td(null, input({ value: ((p.access || {}).users || []).join(', '), placeholder: 'no login', 'aria-label': 'content users' })),
      td('actions', h('button', { type: 'button', class: 'small', onclick: () => tr.remove() }, 'Remove')));
    add(pubRows, tr);
  };
  (spec.publications || []).forEach(addPub);
  if (!name && !(spec.publications || []).length) addPub();

  // What can be chosen depends on what was chosen before: the source
  // decides the type and the strategies, the strategy the remaining fields.
  const typeField = field('Type', els.type);
  const keyField = field('Signing key', els.key, ' ');
  const keyHint = keyField.querySelector('.hint');
  const scheduleField = field('Schedule (cron)', els.schedule, 'Empty: only manual syncs.');
  const uploadsRow = check('Also accept uploaded packages', els.uploads);
  const resignRow = check('Replace the upstream signature with ours', els.resign);
  const filterSet = h('fieldset', null, h('legend', null, 'Filters'),
    h('div', { class: 'grid3' }, field('Architectures', els.arches.input, 'Empty: all', els.arches.el), field('Include names', els.include, 'Globs, comma separated'), field('Exclude names', els.exclude)),
    h('div', { class: 'grid3' }, field('Keep newest versions', els.newest, 'Empty: every version'), field('Built after', els.newer), field('Built before', els.older)));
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
    keyHint.textContent = needsKey ? 'Required: the changed metadata is signed with it.' : 'Signs the generated metadata. Without a key the repository is not signed.';
    fill(strategyNote, {
      mirror: 'Packages and metadata are copied unchanged; clients can keep using the upstream key.',
      prune: 'For repositories that do not let you download everything they list, and for filters.',
      rebuild: 'New metadata from the package files: combines remotes, filters and uploads.',
      hosted: 'Your own packages: upload them in the web UI, with the CLI or the API. Every upload publishes a new snapshot; older versions of a package stay installable until you remove them.',
    }[st]);
    els.arches.setOptions(ARCHES[els.type.value] || []);
    pubRows.querySelectorAll('input[aria-label="publication path"]').forEach((i) => { i.placeholder = pubExample(); });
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
    if ((st === 'prune' || s.resign) && !s.signing_key) throw new Error('Choose a signing key (create or import one under “Signing keys”).');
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
    h('div', { class: 'grid2' }, field('Name', els.name, 'Letters, digits, -, _ and .'), field('Packages come from', els.remote, 'A remote is an upstream repository; create it under “Remotes” first.')),
    h('div', { class: 'grid2' }, typeField, field('Operating system', els.os, 'Only for the logo next to the name.')),
    h('div', { class: 'field' }, h('div', { class: 'label-row' }, h('label', { for: (els.strategy.id = 'repo-strategy') }, 'Strategy'), help(HELP.strategies)), els.strategy, strategyNote),
    uploadsRow,
    resignRow,
    h('div', { class: 'grid3' }, keyField, scheduleField, field('Snapshots to keep', els.keep, 'Published snapshots are always kept.')),
    filterSet,
    h('fieldset', null, h('legend', null, 'Publications'),
      h('table', null, h('thead', null, h('tr', null, h('th', null, 'Path'), h('th', null, 'Follow latest'), h('th', null, 'Allowed networks'), h('th', null, 'Content users'), h('th'))), pubRows),
      h('button', { type: 'button', class: 'small', onclick: () => addPub({ follow: 'latest' }) }, 'Add publication'),
      h('div', { class: 'hint' }, 'Pinned publications (no “follow latest”) change only by promotion.')),
    field('Advanced settings (JSON)', els.advanced, 'Other fields of the repository, e.g. "apt" or "upload_gpg_keys", as in the configuration files.'),
    out, buttons,
  ]);
  add(el, h('div', { class: 'head' }, title([link('#/repositories', 'Repositories'), name ? repoLink(name) : null].filter(Boolean), name ? 'Edit' : 'New', HELP.repoEdit)), form);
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
    td(null, r.gpg_keys && r.gpg_keys.length ? badge('verified', 'ok') : badge('not checked', 'warn')),
    td(null, usedBy(r.name).map((n, i) => [i ? ', ' : '', repoLink(n)]))));
  add(el, h('div', { class: 'head' }, title([], 'Remotes', HELP.remotes), spacer(),
    can('admin') ? link('#/remotes/new', h('span', { class: 'button primary' }, 'New remote')) : null),
  panel(null, table(['Remote', 'Type', 'URL', 'Login', 'Signature', 'Used by'], rows, 'No remotes yet.')));
}

function authText(a) {
  if (!a) return 'none';
  if (a.type === 'basic') return `user ${a.username}, password ${a.password ? 'stored (hidden)' : `from ${a.password_file}`}`;
  return `bearer token ${a.token ? 'stored (hidden)' : `from ${a.token_file}`}`;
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
        fill(result, msg('warn', 'Testing…'));
        const t = await busy(ev.target, () => api('POST', `/remotes/${enc(name)}/test`, {}));
        if (!t) { fill(result); return; }
        fill(result, t.ok
          ? panel('Connection test', msg('ok', `Connection works (${t.report.duration_secs.toFixed(1)} s).`), kv([
            ['Upstream', t.report.transport],
            ['Found', h('div', null, t.report.details.map((d) => h('div', null, d)))],
            ['Signature', t.report.signature ? h('span', { class: 'mono' }, `verified, key ${t.report.signature}`) : 'not checked (no gpg_keys)'],
          ]))
          : panel('Connection test', msg('error', t.error)));
      },
    }, 'Test connection'));
  }
  if (can('admin')) {
    actions.push(link(`#/remotes/${enc(name)}/edit`, h('span', { class: 'button' }, 'Edit')));
    actions.push(h('button', {
      type: 'button', class: 'danger',
      onclick: async (ev) => {
        if (!await confirmBox(`Delete remote ${name}?`, 'Repositories using it can no longer sync.')) return;
        if (await busy(ev.target, () => api('DELETE', `/remotes/${enc(name)}`)) !== undefined) { toast(`Remote ${name} deleted.`); go('#/remotes'); }
      },
    }, 'Delete'));
  }
  const skips = await api('GET', `/remotes/${enc(name)}/skips`);
  const recheck = can('operator') && skips.length ? h('button', {
    type: 'button',
    onclick: async (ev) => {
      const x = await busy(ev.target, () => api('POST', `/remotes/${enc(name)}/recheck`, {}));
      if (x) toast(`${x.expired} package(s) will be requested again at the next sync.`);
    },
  }, 'Ask again at next sync') : null;
  add(el, 
    h('div', { class: 'head' }, title([link('#/remotes', 'Remotes')], [osIcon(detectOs(null, `${name} ${spec.url}`)), name], HELP.remotes), badge(spec.type), spacer(), actions),
    result,
    panel('Configuration', kv([
      ['URL', h('span', { class: 'mono' }, spec.url)],
      spec.mirrors ? ['Mirrors', spec.mirrors.map((m) => h('div', { class: 'mono' }, m))] : null,
      spec.mirrorlist ? ['Mirror list', spec.mirrorlist] : null,
      ['Login', authText(spec.auth)],
      ['Signature keys', spec.gpg_keys && spec.gpg_keys.length ? spec.gpg_keys.map((k) => h('div', { class: 'mono' }, k)) : 'none – the metadata signature is not checked'],
      spec.suites ? ['Suites', spec.suites.join(', ')] : null,
      spec.components ? ['Components', spec.components.join(', ')] : null,
      spec.architectures ? ['Architectures', spec.architectures.join(', ')] : null,
      ['Inaccessible packages', spec.on_inaccessible === 'skip' ? `skip (limit ${spec.max_inaccessible || 'none'}, ask again after ${spec.recheck_inaccessible || '7d'})` : 'fail the sync'],
      spec.proxy ? ['Proxy', spec.proxy] : null,
      spec.bandwidth_limit ? ['Bandwidth limit', `${spec.bandwidth_limit}/s`] : null,
    ])),
    panel(`Skip report (${skips.length})`,
      h('p', { class: 'muted small' }, 'Packages listed upstream that this remote may not download. They are left out of pruned repositories and not requested again until the recheck interval has passed.'),
      table(['Package file', 'Reason', 'HTTP', 'First seen', 'Last checked'], skips.map((s) => h('tr', null,
        td('mono small', s.path), td('small', s.reason), td('num', s.status ? String(s.status) : '–'), td('small', when(s.first_seen)), td('small', s.last_checked ? when(s.last_checked) : 'at next sync'))),
      'No inaccessible packages.'),
      recheck));
}

async function pageRemoteEdit(el, name) {
  if (!can('admin')) { add(el, msg('error', 'Editing remotes needs the admin role.')); return; }
  const spec = name ? (await api('GET', `/remotes/${enc(name)}`)).spec : { type: 'rpm' };
  const a = spec.auth || {};
  const stored = (a.type === 'basic' && !!a.password) || (a.type === 'bearer' && !!a.token);
  const els = {
    name: input({ value: spec.name || '', required: true, disabled: !!name, autocomplete: 'off' }),
    type: select(['rpm', 'deb'], spec.type, { disabled: !!name }),
    url: input({ value: spec.url || '', required: true, class: 'mono', placeholder: 'https://example.org/el9/os/x86_64/' }),
    mirrors: h('textarea', { rows: 2, value: (spec.mirrors || []).join('\n'), 'aria-label': 'mirrors' }),
    authType: select([['', 'none'], ['basic', 'user name and password'], ['bearer', 'bearer token']], a.type || ''),
    user: input({ value: a.username || '', autocomplete: 'off' }),
    secret: input({ type: 'password', autocomplete: 'new-password', placeholder: stored ? 'stored – leave empty to keep' : '' }),
    secretFile: input({ value: a.password_file || a.token_file || '', class: 'mono', placeholder: '/etc/rustyrepo/secret' }),
    keys: h('textarea', { rows: 2, value: (spec.gpg_keys || []).join('\n'), class: 'mono', 'aria-label': 'signature keys' }),
    onInacc: select([['fail', 'fail the sync'], ['skip', 'skip them (strategy prune)']], spec.on_inaccessible || 'fail'),
    maxInacc: input({ value: spec.max_inaccessible || '', placeholder: 'e.g. 60%' }),
    recheck: input({ value: spec.recheck_inaccessible || '', placeholder: '7d' }),
    suites: input({ value: (spec.suites || []).join(', '), placeholder: 'trixie, trixie-updates' }),
    components: input({ value: (spec.components || []).join(', '), placeholder: 'main' }),
    arches: multiPick(spec.architectures || [], ARCHES.deb),
    sources: h('input', { type: 'checkbox', checked: !!spec.sources }),
    advanced: advancedArea(spec, REMOTE_FORM_KEYS),
  };
  const userField = field('User name', els.user);
  const debFields = h('fieldset', null, h('legend', null, 'APT'),
    h('div', { class: 'grid3' }, field('Suites', els.suites), field('Components', els.components, 'Empty: all'), field('Architectures', els.arches.input, 'Empty: all', els.arches.el)),
    check('Mirror source packages', els.sources));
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
      else throw new Error(t === 'basic' ? 'Give a password or a password file.' : 'Give a token or a token file.');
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
    h('div', { class: 'grid2' }, field('Name', els.name), field('Type', els.type)),
    field('URL', els.url, 'https://, http://, rsync://, ssh://user@host/path or file://'),
    field('Mirrors (one per line)', els.mirrors, 'Same content, tried when the URL fails.'),
    h('fieldset', null, h('legend', null, 'Login'),
      h('div', { class: 'grid2' }, field('Method', els.authType), userField),
      h('div', { class: 'grid2' }, field('Password or token', els.secret, 'Stored encrypted; never shown again.'), field('…or read from file on the server', els.secretFile))),
    field('Signature keys (files on the server, one per line)', els.keys, 'When set, the upstream metadata must carry a valid signature by one of these keys.'),
    h('fieldset', null, h('legend', null, 'Packages upstream refuses (partial access)'),
      h('div', { class: 'grid3' }, field('When found', els.onInacc), field('At most', els.maxInacc, 'Number or percentage'), field('Ask again after', els.recheck))),
    debFields,
    field('Advanced settings (JSON)', els.advanced, 'Other fields as in the configuration files: tls, proxy, downloads, bandwidth_limit, timeout, retries, ssh_key, treeinfo, …'),
    out, buttons,
  ]);
  add(el, h('div', { class: 'head' }, title([link('#/remotes', 'Remotes'), name ? link(`#/remotes/${enc(name)}`, name) : null].filter(Boolean), name ? 'Edit' : 'New', HELP.remoteEdit)), form);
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
      const filter = input({ placeholder: 'filter', 'aria-label': 'filter files' });
      const body = h('div');
      const draw = () => {
        const f = filter.value.toLowerCase();
        const hits = r.files.filter((x) => x.path.toLowerCase().includes(f));
        fill(body, table(['Path', 'Kind', ['Size', 'num']], hits.slice(0, 500).map((x) => h('tr', null, td('mono small', x.path), td('small', x.kind), td('num', fmt.bytes(x.size))))),
          hits.length > 500 ? h('div', { class: 'muted small' }, `${hits.length - 500} more – refine the filter.`) : null);
      };
      filter.addEventListener('input', draw);
      draw();
      fill(files, panel(`Files (${r.files.length})`, filter, body));
      ev.target.remove();
    },
  }, 'Show files');
  const pkgRows = (list) => list.map((p) => h('tr', null, td(null, p.name), td('mono small', p.version), td('small', p.arch), td('mono small muted', p.path)));
  add(el, 
    h('div', { class: 'head' }, title([link('#/repositories', 'Repositories'), ...(repo ? [repoLink(repo.name), link(`#/repositories/${enc(repo.name)}?tab=snapshots`, 'Snapshots')] : [])], `#${id}`, HELP.snapshot), spacer(), showFiles),
    panel(null, kv([
      ['Created', fmt.time(s.created_at)],
      ['Job', s.job_id ? jobLink(s.job_id) : '–'],
      ['Packages', String(sum.packages ?? '?')],
      ['Files', `${s.file_count} (${fmt.bytes(s.total_size)})`],
      sum.signature ? ['Upstream signature', h('span', { class: 'mono' }, sum.signature)] : null,
      sum.warnings && sum.warnings.length ? ['Warnings', sum.warnings.map((w) => h('div', null, w))] : null,
    ])),
    panel(d.base ? `Changes since snapshot #${d.base}` : 'Contents (no earlier snapshot)',
      h('div', { class: 'cards' }, card('Added', d.added.length), card('Updated', d.updated.length), card('Removed', d.removed.length),
        card('Skipped', d.skipped.length), card('Metadata files changed', d.other_changed)),
      d.updated.length ? [h('h3', null, 'Updated'), table(['Package', 'From', 'To', 'Arch'], d.updated.map((u) => h('tr', null,
        td(null, u.name), td('mono small', u.from.join(', ')), td('mono small', u.to.join(', ')), td('small', u.arch))))] : null,
      d.added.length ? [h('h3', null, 'Added'), table(['Package', 'Version', 'Arch', 'File'], pkgRows(d.added))] : null,
      d.removed.length ? [h('h3', null, 'Removed'), table(['Package', 'Version', 'Arch', 'File'], pkgRows(d.removed))] : null,
      d.skipped.length ? [h('h3', null, 'Skipped (inaccessible upstream)'), table(['File', 'Reason', ''], d.skipped.map((x) => h('tr', null,
        td('mono small', x.path), td('small', x.reason), td('small muted', x.cached ? 'from skip list' : 'refused'))))] : null),
    files);
}

async function pagePublications(el) {
  const [pubs, repos] = await Promise.all([api('GET', '/publications'), repositories(true)]);
  const names = {};
  repos.forEach((r) => { names[r.repository.id] = r.repository.name; });
  add(el, h('div', { class: 'head' }, title([], 'Publications', HELP.publications)),
    panel(null, h('p', { class: 'muted small' }, 'Paths on the content listener. “Follows latest” publications move with every sync; pinned ones only by promotion.'),
      publicationsTable(pubs.sort((a, b) => a.path.localeCompare(b.path)), names, false)));
}

// ------------------------------------------------------------------- jobs

async function pageJobs(el, q) {
  const repos = await repositories();
  const repo = select([['', 'all repositories'], ...repos.map((r) => r.repository.name)], q.get('repository') || '', { 'aria-label': 'repository' });
  const st = select([['', 'all states'], 'queued', 'running', 'succeeded', 'warning', 'failed', 'cancelled'], q.get('state') || '', { 'aria-label': 'state' });
  const apply = () => {
    const p = new URLSearchParams();
    if (repo.value) p.set('repository', repo.value);
    if (st.value) p.set('state', st.value);
    go(`#/jobs${p.toString() ? `?${p}` : ''}`);
  };
  repo.addEventListener('change', apply);
  st.addEventListener('change', apply);
  const body = h('div');
  add(el, h('div', { class: 'head' }, title([], 'Jobs', HELP.jobs), spacer(), h('div', { class: 'inline' }, repo, st)), body);
  const refresh = async () => {
    const p = new URLSearchParams({ limit: '200' });
    if (q.get('repository')) p.set('repository', q.get('repository'));
    if (q.get('state')) p.set('state', q.get('state'));
    fill(body, panel(null, table(jobHeaders, jobRows(await api('GET', `/jobs?${p}`)), 'No jobs match.')));
  };
  await refresh();
  every(5000, refresh);
}

async function pageJob(el, id) {
  const head = h('div');
  const info = h('div');
  const log = h('pre', { class: 'log', id: 'job-log', 'aria-label': 'job log' });
  const drawJob = (j) => {
    const active = j.state === 'queued' || j.state === 'running';
    const cancel = active && can('operator') ? h('button', {
      type: 'button', class: 'danger',
      onclick: async (ev) => {
        if (!await confirmBox(`Cancel job #${id}?`, 'A running sync stops; no snapshot is created.', 'Cancel job')) return;
        if (await busy(ev.target, () => api('POST', `/jobs/${id}/cancel`, {}))) toast(`Job #${id} cancelled.`);
      },
    }, 'Cancel job') : null;
    fill(head, h('div', { class: 'head' }, title([link('#/jobs', 'Jobs')], `#${id}`, HELP.jobs), stateBadge(j.state), spacer(), cancel));
    const stats = j.stats && Object.keys(j.stats).length ? j.stats : null;
    fill(info, 
      j.error ? msg('error', j.error) : null,
      panel(null, kv([
        ['Kind', j.kind],
        ['Repository', repoLink(j.repository)],
        ['Requested by', j.requested_by],
        ['Created', fmt.time(j.created_at)],
        ['Started', fmt.time(j.started_at)],
        ['Finished', fmt.time(j.finished_at)],
        ['Duration', jobDuration(j)],
        stats && stats.snapshot_id ? ['Snapshot', snapLink(stats.snapshot_id)] : null,
      ]), stats ? h('details', null, h('summary', { class: 'muted' }, 'Statistics'), h('pre', null, JSON.stringify(stats, null, 2))) : null));
  };
  drawJob(await api('GET', `/jobs/${id}`));
  add(el, head, info, panel('Log', log));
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
    td('small', k.external_command ? 'external signer' : 'stored'),
    td('small', when(k.created_at)),
    td('actions', h('a', { href: `/api/v1/keys/${enc(k.name)}`, download: `${k.name}.asc`, class: 'button small' }, 'Public key'),
      can('admin') ? [' ', h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(`Delete key ${k.name}?`, 'Repositories signed with it can no longer be updated. Clients keep the old public key.')) return;
          if (await busy(ev.target, () => api('DELETE', `/keys/${enc(k.name)}`)) !== undefined) { toast(`Key ${k.name} deleted.`); render(); }
        },
      }, 'Delete')] : null)));
  add(el, h('div', { class: 'head' }, title([], 'Signing keys', HELP.keys)),
    panel(null, table(['Name', 'Fingerprint', 'Kind', 'Created', ''], rows, 'No signing keys.')));
  if (can('admin')) {
    const name = input({ required: true, autocomplete: 'off' });
    const uid = input({ required: true, placeholder: 'Example Repo Signing <repo@example.com>' });
    const algo = select([['ed25519', 'Ed25519 (modern)'], ['rsa4096', 'RSA 4096 (works with every client)']], 'rsa4096');
    const go_ = h('button', { type: 'submit', class: 'primary' }, 'Generate');
    add(el, panel('Generate a key', h('form', {
      onsubmit: async (ev) => {
        ev.preventDefault();
        const r = await busy(go_, () => api('POST', '/keys', { name: name.value.trim(), uid: uid.value.trim(), algo: algo.value }));
        if (r) { toast(`Key ${r.name} generated.`); render(); }
      },
    }, h('div', { class: 'grid3' }, field('Name', name), field('User id', uid), field('Algorithm', algo)), go_)));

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
          toast('This file is not an ASCII-armored secret key. Export it with: gpg --armor --export-secret-keys KEYID', 'error');
          file.value = '';
          return;
        }
        secret.value = text;
        if (!iname.value) iname.value = f.name.replace(/\.[^.]*$/, '').replace(/[^A-Za-z0-9._-]/g, '-');
      },
    });
    const pass = input({ type: 'password', autocomplete: 'new-password' });
    const imp = h('button', { type: 'submit', class: 'primary' }, 'Import');
    add(el, panel('Import an existing key', h('form', {
      onsubmit: async (ev) => {
        ev.preventDefault();
        const body = { name: iname.value.trim(), secret_key: secret.value };
        if (pass.value) body.passphrase = pass.value;
        const r = await busy(imp, () => api('POST', '/keys/import', body));
        if (r) { secret.value = ''; pass.value = ''; toast(`Key ${r.name} imported.`); render(); }
      },
    }, h('div', { class: 'grid3' }, field('Key name', iname), field('Key file', file, 'Or paste the key below.'),
      field('Passphrase', pass, 'Only if the key has one. It unlocks the key once and is not stored.')),
    field('Secret key (ASCII-armored)', secret, 'The key is stored encrypted with the master key. Clients keep trusting it: the fingerprint does not change.'),
    imp)));
  }
}

// ----------------------------------------------------------------- access

function tokenRows(tokens, del) {
  return tokens.map((t) => h('tr', null,
    td(null, t.name),
    td('small', t.owner || 'service'),
    td(null, badge(t.role)),
    td('small', t.repositories ? t.repositories.join(', ') : 'all'),
    td('small', t.created_by),
    td('small', t.last_used ? when(t.last_used) : 'never'),
    td('small', t.expires_at ? fmt.time(t.expires_at) : 'never'),
    td('actions', h('button', {
      type: 'button', class: 'small danger',
      onclick: async (ev) => {
        if (!await confirmBox(`Revoke token ${t.name}?`, 'Clients using it are refused from now on.', 'Revoke')) return;
        if (await busy(ev.target, () => api('DELETE', del(t))) !== undefined) { toast(`Token ${t.name} revoked.`); render(); }
      },
    }, 'Revoke'))));
}
const tokenHeaders = ['Name', 'Owner', 'Role', 'Repositories', 'Created by', 'Last used', 'Expires', ''];

function tokenForm(path, roles, withRepos) {
  const name = input({ required: true, autocomplete: 'off' });
  const role = select(roles, roles[0]);
  const repos = input({ placeholder: 'all' });
  const expires = input({ placeholder: withRepos ? 'never (e.g. 90d)' : '30d' });
  const submit = h('button', { type: 'submit', class: 'primary' }, 'Create token');
  return h('form', {
    onsubmit: async (ev) => {
      ev.preventDefault();
      const body = { name: name.value.trim(), role: role.value };
      if (withRepos && words(repos.value).length) body.repositories = words(repos.value);
      if (expires.value.trim()) body.expires_in = expires.value.trim();
      const r = await busy(submit, () => api('POST', path, body));
      if (r) {
        await showSecret(`Token ${r.name}`, r.token, 'Copy the token now: it is not shown again. Use it as "Authorization: Bearer <token>".');
        render();
      }
    },
  }, h('div', { class: withRepos ? 'grid2' : 'grid3' }, field('Name', name), field('Role', role),
    withRepos ? field('Limit to repositories', repos, 'Comma separated') : null, field('Expires after', expires)), submit);
}

async function pageAccess(el) {
  if (!can('admin')) { add(el, msg('error', 'This page needs the admin role.')); return; }
  const [tokens, users, sessions] = await Promise.all([api('GET', '/tokens'), api('GET', '/content-users'), api('GET', '/sessions')]);
  const service = tokens.filter((t) => t.kind === 'service');
  const personal = tokens.filter((t) => t.kind !== 'service');
  const cuName = input({ required: true, autocomplete: 'off' });
  const cuPass = input({ type: 'password', required: true, autocomplete: 'new-password', minlength: 8 });
  const cuSubmit = h('button', { type: 'submit', class: 'primary' }, 'Set password');
  add(el, 
    h('div', { class: 'head' }, title([], 'Access', HELP.access)),
    panel('Service accounts', h('p', { class: 'muted small' }, 'API tokens for automation (CI, scripts). Each has a role and may be limited to repositories.'),
      table(tokenHeaders, tokenRows(service, (t) => `/tokens/${t.id}`), 'No service tokens.'),
      h('h3', null, 'New service token'), tokenForm('/tokens', ['viewer', 'operator', 'admin'], true)),
    panel('Personal tokens', h('p', { class: 'muted small' }, 'Created by users for the CLI; they end with the user’s directory account.'),
      table(tokenHeaders, tokenRows(personal, (t) => `/tokens/${t.id}`), 'No personal tokens.')),
    panel('Content users', h('p', { class: 'muted small' }, 'HTTP basic-auth users for publications with access rules (package clients, not the UI).'),
      table(['User', ''], users.map((u) => h('tr', null, td(null, u), td('actions', h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(`Delete content user ${u}?`, 'Package clients using it are refused.')) return;
          if (await busy(ev.target, () => api('DELETE', `/content-users/${enc(u)}`)) !== undefined) { toast(`Content user ${u} deleted.`); render(); }
        },
      }, 'Delete')))), 'No content users.'),
      h('form', {
        class: 'inline',
        onsubmit: async (ev) => {
          ev.preventDefault();
          const r = await busy(cuSubmit, () => api('PUT', `/content-users/${enc(cuName.value.trim())}`, { password: cuPass.value }));
          if (r !== undefined) { toast(`Password of ${cuName.value.trim()} set.`); render(); }
        },
      }, field('User', cuName), field('Password (min. 8)', cuPass), cuSubmit)),
    panel('Sessions', table(['Principal', 'Role', 'Address', 'Browser', 'Started', 'Last seen', 'Expires', ''], sessions.map((s) => h('tr', null,
      td(null, s.principal), td(null, badge(s.role)), td('small mono', s.ip || '–'), td('small muted', (s.user_agent || '').slice(0, 60)),
      td('small', when(s.created_at)), td('small', when(s.last_seen)), td('small', fmt.time(s.expires_at)),
      td('actions', h('button', {
        type: 'button', class: 'small danger',
        onclick: async (ev) => {
          if (!await confirmBox(`Log out ${s.principal} everywhere?`, 'Ends all sessions of this user and revokes their personal tokens.', 'Log out')) return;
          const r = await busy(ev.target, () => api('DELETE', `/sessions?principal=${enc(s.principal)}`));
          if (r) { toast(`${r.sessions} session(s) ended, ${r.tokens} token(s) revoked.`); if (s.principal === state.me.principal) { state.me = null; go('#/login'); } else render(); }
        },
      }, 'End sessions')))), 'No sessions.')));
}

async function pageAccount(el) {
  const me = state.me;
  add(el, h('div', { class: 'head' }, title([], 'My account', HELP.account)),
    panel(null, kv([
      ['Signed in as', me.principal],
      ['Via', me.kind],
      ['Role', me.role],
      ['Session ends', me.expires_at ? fmt.time(me.expires_at) : '–'],
    ])));
  if (me.kind !== 'ldap' && me.kind !== 'oidc') return;
  const tokens = await api('GET', '/auth/tokens');
  const roles = ROLES.slice(0, ROLES.indexOf(me.role) + 1).reverse();
  add(el, panel('Personal tokens', h('p', { class: 'muted small' }, 'For the CLI and scripts acting as you. A token never has more than your current role and stops working when your directory account loses it.'),
    table(tokenHeaders, tokenRows(tokens, (t) => `/auth/tokens/${t.id}`), 'No personal tokens.'),
    h('h3', null, 'New personal token'), tokenForm('/auth/tokens', roles, false)));
}

async function pageAudit(el, q) {
  if (!can('admin')) { add(el, msg('error', 'The audit log needs the admin role.')); return; }
  const action = input({ value: q.get('action') || '', placeholder: 'action prefix, e.g. root.', 'aria-label': 'action' });
  const actor = input({ value: q.get('actor') || '', placeholder: 'actor', 'aria-label': 'actor' });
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
  add(el, h('div', { class: 'head' }, title([], 'Audit log', HELP.audit), spacer(), h('form', {
    class: 'inline',
    onsubmit: (ev) => {
      ev.preventDefault();
      const n = new URLSearchParams();
      if (action.value.trim()) n.set('action', action.value.trim());
      if (actor.value.trim()) n.set('actor', actor.value.trim());
      go(`#/audit${n.toString() ? `?${n}` : ''}`);
    },
  }, action, actor, h('button', { type: 'submit' }, 'Filter'))),
  panel(null, table(['Time', 'Actor', 'Action', 'Target', 'Source', 'Details'], rows, 'No entries.')));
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
