// A small Markdown renderer for the built-in documentation (docs/*.md).
// It builds DOM nodes and never parses markup, so text in a document cannot
// become HTML. Supported: headings, paragraphs, fenced code, lists (nested,
// with code and paragraphs inside items), tables, block quotes, rules;
// inline code, bold, emphasis, links.

/** GitHub-style heading anchors: `slug('5. Configuration (x)')` → `5-configuration-x`. */
export function slugger() {
  const seen = new Map();
  return (text) => {
    const base = text.toLowerCase().replace(/[^\p{L}\p{N} _-]/gu, '').trim().replace(/ /g, '-');
    const n = seen.get(base) || 0;
    seen.set(base, n + 1);
    return n ? `${base}-${n}` : base;
  };
}

/** Heading text without inline markup. */
export const plain = (s) => s.replace(/`([^`]*)`/g, '$1').replace(/\*\*([^*]+)\*\*/g, '$1').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1');

/** The headings of a document: [{ level, text, slug }]. */
export function headings(text) {
  const slug = slugger();
  const out = [];
  let fence = null;
  for (const line of text.split('\n')) {
    const f = line.match(/^\s*(```+|~~~+)/);
    if (f) { fence = fence ? null : f[1]; continue; }
    if (fence) continue;
    const m = line.match(/^(#{1,6})\s+(.*?)\s*#*$/);
    if (m) out.push({ level: m[1].length, text: plain(m[2]), slug: slug(plain(m[2])) });
  }
  return out;
}

const INLINE = /(`+)(.+?)\1|\*\*(.+?)\*\*|\[([^\]]+)\]\(([^)\s]+)\)|<(https?:[^>\s]+)>|\*([^*\s](?:[^*]*[^*\s])?)\*/g;

/**
 * Renders `text` into `root`. `el(tag, attrs, ...children)` creates elements;
 * `href(target)` maps a link target to { href, external } or null (no link).
 */
export function render(root, text, el, href) {
  const slug = slugger();

  function inline(s) {
    const out = [];
    let last = 0;
    for (const m of s.matchAll(INLINE)) {
      if (m.index > last) out.push(s.slice(last, m.index));
      last = m.index + m[0].length;
      if (m[1]) out.push(el('code', null, m[2]));
      else if (m[3] !== undefined) out.push(el('strong', null, inline(m[3])));
      else if (m[4] !== undefined || m[6] !== undefined) {
        const target = m[5] || m[6];
        const label = m[4] !== undefined ? inline(m[4]) : [m[6]];
        const to = href(target);
        if (!to) out.push(el('span', null, label));
        else if (to.external) out.push(el('a', { 'data-external': to.href, rel: 'noopener noreferrer', target: '_blank' }, label));
        else out.push(el('a', { href: to.href }, label));
      } else out.push(el('em', null, inline(m[7])));
    }
    if (last < s.length) out.push(s.slice(last));
    return out;
  }

  const cells = (line) => line.trim().replace(/^\||\|$/g, '').split(/(?<!\\)\|/).map((c) => c.trim().replace(/\\\|/g, '|'));
  const isRow = (l) => /^\s*\|.*\|\s*$/.test(l);
  const isSep = (l) => /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(l);
  const marker = (l) => l.match(/^(\s*)([-*+]|\d+[.)])\s+(.*)$/);
  const indent = (l) => l.match(/^\s*/)[0].length;

  function blocks(lines, into) {
    let i = 0;
    while (i < lines.length) {
      const line = lines[i];
      if (!line.trim()) { i++; continue; }
      const fence = line.match(/^(\s*)(```+|~~~+)\s*([\w+-]*)/);
      if (fence) {
        const body = [];
        i++;
        while (i < lines.length && !lines[i].trim().startsWith(fence[2])) body.push(lines[i++].slice(Math.min(fence[1].length, indent(lines[i - 1]))));
        i++;
        into.append(el('pre', null, el('code', fence[3] ? { 'data-lang': fence[3] } : null, body.join('\n'))));
        continue;
      }
      const head = line.match(/^(#{1,6})\s+(.*?)\s*#*$/);
      if (head) {
        const level = head[1].length;
        into.append(el(`h${Math.min(level + 1, 6)}`, { id: `doc-${slug(plain(head[2]))}`, class: `doc-h${level}` }, inline(head[2])));
        i++;
        continue;
      }
      if (/^\s*(-{3,}|\*{3,}|_{3,})\s*$/.test(line)) { into.append(el('hr')); i++; continue; }
      if (isRow(line) && i + 1 < lines.length && isSep(lines[i + 1])) {
        const head = cells(line);
        const body = el('tbody');
        i += 2;
        while (i < lines.length && isRow(lines[i])) {
          body.append(el('tr', null, cells(lines[i]).map((c) => el('td', null, inline(c)))));
          i++;
        }
        into.append(el('div', { class: 'table-wrap' }, el('table', null, el('thead', null, el('tr', null, head.map((c) => el('th', null, inline(c))))), body)));
        continue;
      }
      if (/^\s*>/.test(line)) {
        const body = [];
        while (i < lines.length && /^\s*>/.test(lines[i])) body.push(lines[i++].replace(/^\s*>\s?/, ''));
        const q = el('blockquote');
        blocks(body, q);
        into.append(q);
        continue;
      }
      const first = marker(line);
      if (first) {
        const base = first[1].length;
        const list = el(/\d/.test(first[2]) ? 'ol' : 'ul');
        let item = null;
        // The list runs until a non-blank line that is neither one of its
        // items nor indented below them.
        while (i < lines.length) {
          const l = lines[i];
          const m = marker(l);
          if (m && m[1].length === base) {
            if (item) list.append(itemNode(item));
            item = { width: l.length - m[3].length, lines: [m[3]] };
          } else if (!l.trim()) {
            let j = i;
            while (j < lines.length && !lines[j].trim()) j++;
            if (j >= lines.length || indent(lines[j]) <= base && !(marker(lines[j]) && marker(lines[j])[1].length === base)) break;
            item.lines.push('');
          } else if (indent(l) > base) {
            item.lines.push(l.slice(Math.min(indent(l), item.width)));
          } else if (item.lines[item.lines.length - 1] !== '' && !marker(l) && !/^\s*(#|```|~~~|>|\|)/.test(l)) {
            item.lines.push(l.trim()); // lazy continuation of a paragraph
          } else break;
          i++;
        }
        if (item) list.append(itemNode(item));
        into.append(list);
        continue;
      }
      const para = [];
      while (i < lines.length && lines[i].trim() && !/^\s*(#{1,6}\s|```|~~~|>)/.test(lines[i]) && !marker(lines[i])
        && !(isRow(lines[i]) && i + 1 < lines.length && isSep(lines[i + 1]))) para.push(lines[i++].trim());
      into.append(el('p', null, inline(para.join(' '))));
    }
  }

  function itemNode(item) {
    const li = el('li');
    blocks(item.lines, li);
    // A simple item needs no paragraph around its text.
    if (li.children.length === 1 && li.firstElementChild.tagName === 'P') li.replaceChildren(...li.firstElementChild.childNodes);
    return li;
  }

  blocks(text.replace(/\r\n?/g, '\n').split('\n'), root);
  return root;
}
