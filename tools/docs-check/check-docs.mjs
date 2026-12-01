// Validates the repository's Markdown:
//   1. every ```mermaid block parses with the pinned Mermaid version, and
//   2. every relative Markdown link points at a file or directory that exists,
//   3. every relative src="..." and srcset="..." of an HTML tag in the Markdown (an <img>, or the
//      <source> of a <picture>) does too, and
//   4. every `::: in-depth` block of the site (docs/.vitepress/theme/in-depth.ts) is closed, and
//   5. every `#fragment` of such a link, from a README.md or a file under docs/, to a Markdown file
//      names a heading (slugged as GitHub and the docs site do, github-slugger, -1, -2 for repeats) or an `id="..."` of an HTML tag of that file, and
//   6. every Rust crate (a directory with a Cargo.toml under orchestrator/crates/ or
//      orchestrator/bin/) has a README.md next to it, and
//   7. every extension contract page of docs/api says the status that its row of extensions.md says, both ways, and so
//      does the page's row in the contract table of docs/api/README.md,
//   8. a page under docs/ that is not a dated record carries no `path:line` (the evidence belongs to .agents/docs/,
//      ADR 0113), and a page still mixed with one is named in MIXED_PAGES until it is split — then it must leave the
//      list, which is what keeps the list shrinking — and
//   9. every file under .agents/docs/ pairs with the page at the same relative path under docs/, each linking the
//      other, unless it is one of the agents-only files.
// Usage (from the repo root):  npm --prefix tools/docs-check ci && node tools/docs-check/check-docs.mjs
// Exits 1 on any failure, listing file:line for each.
import fs from 'node:fs';
import path from 'node:path';
import { JSDOM } from 'jsdom';
import { readContractTable, readExtensionIndex, STATUS_PATTERN, visibleLines } from '../../docs/.vitepress/extension-index.mjs';

const root = process.cwd();
// dist: the site's build output, which holds a generated .md per page (vitepress-plugin-llms), not sources.
const skipDirs = new Set(['.git', 'node_modules']);
const skipPaths = new Set([path.join(process.cwd(), 'docs', '.vitepress', 'dist')]);

function* markdownFiles(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (skipDirs.has(entry.name) || skipPaths.has(full)) continue;
    if (entry.isSymbolicLink()) continue; // symlinked skills/AGENTS.md are checked at their target
    if (entry.isDirectory()) yield* markdownFiles(full);
    else if (entry.name.endsWith('.md')) yield full;
  }
}

// Mermaid needs a DOM to parse.
const dom = new JSDOM('<!doctype html><html><body></body></html>');
globalThis.window = dom.window;
globalThis.document = dom.window.document;
Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true });
globalThis.DOMParser = dom.window.DOMParser;
globalThis.Element = dom.window.Element;
const { default: mermaid } = await import('mermaid');
mermaid.initialize({ startOnLoad: false });

const lineOf = (src, index) => src.slice(0, index).split('\n').length;
let diagrams = 0, links = 0, images = 0, anchors = 0, pairs = 0;

// `::: name` opens a container and a bare `:::` closes the innermost one; a fenced block is code (the same
// character, at least as long, nothing after it closes it). Returns the line of each `::: in-depth` left open.
function unclosedInDepth(src) {
  const open = [];
  let fence = null;
  const lines = src.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trimStart();
    const f = /^(`{3,}|~{3,})(.*)$/.exec(line);
    if (fence) {
      if (f && f[1][0] === fence.ch && f[1].length >= fence.len && f[2].trim() === '') fence = null;
      continue;
    }
    if (f && !(f[1][0] === '`' && f[2].includes('`'))) { fence = { ch: f[1][0], len: f[1].length }; continue; }
    const m = /^:{3,}\s*(.*?)\s*$/.exec(line);
    if (!m) continue;
    if (m[1] === '') open.pop();
    else open.push({ name: m[1].split(/\s/)[0], line: i + 1 });
  }
  return open.filter((o) => o.name === 'in-depth').map((o) => o.line);
}
const failures = [];

// Docs for people and docs for agents (ADR 0113, adam-rs ADR 0079): `docs/` is what the site publishes and
// carries no `path:line` outside the dated records (the ADRs); the evidence lives in `.agents/docs/` at the
// same relative path, and each pair links the other. A page that is still mixed is named here until it is
// split, so the rule cannot pass by nobody having looked.
const MIXED_PAGES = new Set([
  'docs/architecture.md',
  'docs/open-questions.md',
  'docs/api/locale-v1.md',
  'docs/api/signed-turns-v1.md',
]);
// Dated records keep their evidence as written (ADR 0113, decision 1): the ADRs, and a review of a vendor or a
// dependency whose whole point is the commit it was checked at.
const isDatedRecord = (relPosix) => relPosix.startsWith('docs/decisions/') || /^docs\/vendor-check-\d{4}-\d{2}-\d{2}\.md$/.test(relPosix);
// Any `name.ext:12` whose extension is a file a change is made in. A list rather than "any word after a dot", which
// would read a JSON field (`job.attempt:1`) or a host:port as a citation; `127.0.0.1:9000` and `3.5:1` never match
// either, and a match inside a URL is skipped below.
const CODE_EXT = 'rs|ts|tsx|js|jsx|mjs|cjs|sql|sh|bash|zsh|toml|ya?ml|json|jsonc|mdx?|py|go|java|kt|kts|rb|php|css|scss|sass|less|html?|xml|proto|c|h|cc|cpp|hpp|cs|swift|dart|lock|txt|csv|ini|conf|cfg|env|vue|svelte|ex|exs|erl|hs|ml|clj|lua|pl|scala|zig|nim|tf|tfvars|hcl|gradle';
const PATH_LINE = new RegExp(`\\b[\\w./-]+\\.(?:${CODE_EXT}):\\d+\\b`, 'g');
const linksOut = new Map();

// GitHub's slug of a heading, which is also the docs site's (docs/.vitepress/config.ts sets markdown.anchor.slugify to
// github-slugger), so one link works on both: lowercase, punctuation dropped (not turned into a hyphen: "dispatcher's"
// is "dispatchers", "ask_agent" keeps its underscore), spaces to hyphens, -1, -2 on a repeat.
const githubSlug = (str) => str.toLowerCase().replace(/[^\p{L}\p{M}\p{N}_\- ]/gu, '').replace(/ /g, '-');

// The text markdown-it-anchor slugs: the text and code of the heading, no markup, no image, no HTML tag.
const headingText = (raw) => raw
  .replace(/\s+#+\s*$/, '')
  .replace(/!\[[^\]]*\]\([^)]*\)/g, '')
  .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
  .replace(/\[([^\]]*)\]\[[^\]]*\]/g, '$1')
  .replace(/<[^>]*>/g, '')
  .replace(/`([^`]*)`/g, '$1')
  .replace(/(\*\*|__|\*|~~)/g, '')
  .replace(/(^|\W)_|_(?=\W|$)/g, '$1')
  .trim();

// The anchors of a Markdown file: its headings (ATX or Setext, outside fenced code) and the id="" of its HTML tags.
const anchorCache = new Map();
function anchorsOf(file) {
  const key = file;
  if (anchorCache.has(key)) return anchorCache.get(key);
  const slug = githubSlug;
  const ids = new Set();
  const used = new Map();
  const add = (title) => {
    const base = slug(title);
    let id = base;
    for (let n = used.get(base) ?? 1; used.has(id) || ids.has(id); n++) { id = `${base}-${n}`; used.set(base, n + 1); }
    used.set(id, 1);
    ids.add(id);
  };
  let fence = null;
  const lines = fs.readFileSync(file, 'utf8').split('\n');
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const f = /^\s{0,3}(`{3,}|~{3,})(.*)$/.exec(line);
    if (fence) {
      if (f && f[1][0] === fence.ch && f[1].length >= fence.len && f[2].trim() === '') fence = null;
      continue;
    }
    if (f && !(f[1][0] === '`' && f[2].includes('`'))) { fence = { ch: f[1][0], len: f[1].length }; continue; }
    const h = /^ {0,3}#{1,6}(?:[ \t]+(.*?))?[ \t]*$/.exec(line);
    if (h) { add(headingText(h[1] ?? '')); continue; }
    if (/^ {0,3}(=+|-+)[ \t]*$/.test(line) && i > 0 && /^ {0,3}\S/.test(lines[i - 1]) && !/^\s*([-*+]|\d+[.)]|>|#|\||<)/.test(lines[i - 1])) add(headingText(lines[i - 1].trim()));
    for (const m of line.replace(/`[^`]*`/g, '').matchAll(/<[a-z][^>]*?\sid\s*=\s*(?:"([^"]*)"|'([^']*)')/gi)) ids.add(m[1] ?? m[2]);
  }
  anchorCache.set(key, ids);
  return ids;
}
const checksAnchors = (rel) => path.basename(rel) === 'README.md' || rel.startsWith('docs' + path.sep)
  || rel.startsWith('.agents' + path.sep + 'docs' + path.sep);

// A committed merge conflict. `<<<<<<< ` and `>>>>>>> ` are git's markers at column 0 and never
// legitimate Markdown; `=======` alone is a setext underline, so it counts only inside a block a
// `<<<<<<< ` opened. A file that reached a branch this way has two versions of a paragraph or a
// table in it, and every link in both halves can still resolve, so nothing else here catches it
// (`dev/README.md` did on 2026-11-28).
function conflictMarkers(src) {
  const found = [];
  let opened = null;
  const lines = src.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (/^<<<<<<<(\s|$)/.test(line)) {
      if (opened === null) opened = i + 1;
      found.push({ line: i + 1, marker: '<<<<<<<' });
    } else if (/^=======$/.test(line) && opened !== null) {
      found.push({ line: i + 1, marker: '=======' });
    } else if (/^>>>>>>>(\s|$)/.test(line)) {
      found.push({ line: i + 1, marker: '>>>>>>>' });
      opened = null;
    }
  }
  return { found, unclosed: opened };
}

for (const file of markdownFiles(root)) {
  const rel = path.relative(root, file);
  const src = fs.readFileSync(file, 'utf8');

  const conflict = conflictMarkers(src);
  for (const c of conflict.found) {
    failures.push(`${rel}:${c.line} merge conflict marker ${c.marker} (resolve the block: it is two versions of the same text)`);
  }
  if (conflict.unclosed !== null && !conflict.found.some((c) => c.marker === '>>>>>>>' && c.line > conflict.unclosed)) {
    failures.push(`${rel}:${conflict.unclosed} merge conflict block never closed (no >>>>>>> line after it)`);
  }

  for (const m of src.matchAll(/```mermaid\n([\s\S]*?)```/g)) {
    diagrams++;
    // A diagram on the docs site names itself: Mermaid's accTitle becomes the SVG's <title>, which
    // mermaid.ts hands to the drawing's box as its aria-label. A screen reader otherwise hears the
    // renderer's "Interactive Mermaid diagram" for every drawing on every page.
    if (rel.startsWith('docs' + path.sep) && !/^\s*accTitle\s*:\s*\S/m.test(m[1])) {
      failures.push(`${rel}:${lineOf(src, m.index)} mermaid: no accTitle (say what the diagram shows)`);
    }
    try { await mermaid.parse(m[1]); }
    catch (e) { failures.push(`${rel}:${lineOf(src, m.index)} mermaid: ${String(e.message).split('\n')[0]}`); }
  }

  for (const line of unclosedInDepth(src)) failures.push(`${rel}:${line} unclosed ::: in-depth`);

  // Blank out fenced blocks and inline code spans (keeping line numbers) so
  // example links inside code are not checked.
  const blank = (code) => code.replace(/[^\n]/g, ' ');
  const prose = src
    .replace(/```[\s\S]*?```/g, blank)
    .replace(/`[^`\n]+`/g, blank);

  // A page for people names files, never a line of one: the evidence belongs to `.agents/docs/`. Read from the
  // source with the fenced blocks blanked and the inline code kept, because a citation is almost always written in
  // backticks (a rule that reads `prose`, which blanks them, cannot see one). A page still mixed is named in
  // MIXED_PAGES and excused, and once it no longer carries one it must leave that list: that is what keeps the
  // list shrinking instead of granting a page immunity for good.
  const relPosix = rel.split(path.sep).join('/');
  if (relPosix.startsWith('docs/') && !isDatedRecord(relPosix)) {
    const noFences = src.replace(/```[\s\S]*?```/g, blank);
    const found = [...noFences.matchAll(PATH_LINE)].filter((m) => !/(?:https?:)?\/\//.test(noFences.slice(Math.max(0, m.index - 24), m.index)));
    if (MIXED_PAGES.has(relPosix)) {
      if (found.length === 0) failures.push(`${relPosix}:1 no longer carries a path:line: remove it from MIXED_PAGES (the list can only shrink)`);
    } else {
      for (const m of found) {
        failures.push(`${relPosix}:${lineOf(src, m.index)} path:line in a page for people (${m[0]}): the evidence belongs in .agents/docs/${relPosix.slice('docs/'.length)}`);
      }
    }
  }
  for (const m of prose.matchAll(/\]\(([^)\s]+)\)/g)) {
    const [target, ...frag] = m[1].split('#');
    const fragment = frag.join('#');
    if (/^[a-z][a-z0-9+.-]*:/i.test(target)) continue; // http(s):, mailto:
    let resolved = file; // a bare #fragment is this file's own
    if (target) {
      links++;
      resolved = path.resolve(path.dirname(file), decodeURI(target));
      if (!linksOut.has(file)) linksOut.set(file, new Set());
      linksOut.get(file).add(resolved);
      if (!fs.existsSync(resolved)) {
        failures.push(`${rel}:${lineOf(src, m.index)} broken link: ${m[1]}`);
        continue;
      }
    }
    if (fragment && checksAnchors(rel) && resolved.endsWith('.md') && fs.statSync(resolved).isFile()) {
      anchors++;
      const want = decodeURIComponent(fragment);
      if (!anchorsOf(resolved).has(want)) {
        failures.push(`${rel}:${lineOf(src, m.index)} dead anchor: #${fragment} is no heading or id of ${path.relative(root, resolved)}`);
      }
    }
  }

  // HTML in Markdown: the files an <img> or a <picture>'s <source> names (GitHub shows both
  // themes of a screenshot this way, where ![alt](path) cannot). A srcset is a comma-separated
  // list of "path [descriptor]"; external URLs and data: URIs are not files of this repository.
  for (const tag of prose.matchAll(/<[a-z][^>]*>/gi)) {
    for (const attr of tag[0].matchAll(/\s(src|srcset)\s*=\s*(?:"([^"]*)"|'([^']*)')/gi)) {
      const value = attr[2] ?? attr[3];
      const candidates = attr[1].toLowerCase() === 'srcset' ? value.split(',') : [value];
      for (const candidate of candidates) {
        const target = candidate.trim().split(/\s+/)[0].split('#')[0];
        if (!target || /^([a-z][a-z0-9+.-]*:|\/\/)/i.test(target)) continue; // http(s):, data:, //host
        images++;
        if (!fs.existsSync(path.resolve(path.dirname(file), decodeURI(target)))) {
          failures.push(`${rel}:${lineOf(src, tag.index + attr.index)} broken ${attr[1].toLowerCase()}: ${target}`);
        }
      }
    }
  }
}

// The extension contract pages say the status the index says (ANR-925). Each row of docs/api/extensions.md links its
// contract page (A2UI: a section of agui.md); that page has exactly one `- **Status:**` line before its first section (or
// in the linked section) that starts with the row's icon and word. A page that declares an extension URI must have a row.
// Only what a reader sees counts (visibleLines: no fenced block, no HTML comment). The one line is a `- **Status:**`
// bullet at column 0; a status bullet written any other way (indented, `*`, `+`, numbered, quoted, `__`) is counted too,
// so a second one cannot hide.
const statusBullet = /^[\s>]*(?:[-*+]|\d+[.)])\s+(\*\*|__)\s*status\s*(?::\s*\1|\1\s*:)/i;
// These rows have no contract page in docs/api: a new row without a page is a failure until it is named here.
const rowsWithoutPage = new Set(['Identity', 'Build', 'Credential request']);
let statuses = 0;
const indexRel = path.join('docs', 'api', 'extensions.md');
const apiDir = path.join(root, 'docs', 'api');
if (fs.existsSync(path.join(root, indexRel))) {
  const rows = readExtensionIndex(fs.readFileSync(path.join(root, indexRel), 'utf8'));
  if (!rows.length) failures.push(`${indexRel}:1 no extension table (| Extension | URI suffix | Status | …) found`);
  const listed = new Set();
  for (const row of rows) {
    const at = `${indexRel}:${row.line}`;
    if (row.malformed) {
      failures.push(`${at} ${row.malformed}`);
      continue;
    }
    if (!row.status) failures.push(`${at} ${row.name}: status does not start with an icon and word of the legend`);
    if (!row.page) {
      if (!rowsWithoutPage.has(row.name)) failures.push(`${at} ${row.name}: the Contract column links no page of docs/api`);
      continue;
    }
    if (rowsWithoutPage.has(row.name)) failures.push(`${at} ${row.name}: now links a page; take it off rowsWithoutPage in tools/docs-check`);
    const { file, anchor } = row.page;
    listed.add(file);
    const rel = path.join('docs', 'api', file);
    if (!fs.existsSync(path.join(root, rel))) {
      failures.push(`${at} ${row.name}: its contract page ${rel} does not exist`);
      continue;
    }
    const lines = visibleLines(fs.readFileSync(path.join(root, rel), 'utf8'));
    // The part that holds the status line: before the first section, or the section the row links.
    let from = 0;
    if (anchor) {
      from = lines.findIndex((l) => /^##+ /.test(l) && githubSlug(headingText(l.replace(/^#+ /, ''))) === anchor);
      if (from < 0) {
        failures.push(`${at} ${row.name}: ${rel} has no section #${anchor}`);
        continue;
      }
    }
    let to = lines.findIndex((l, i) => i > from && (anchor ? /^##+ / : /^## /).test(l));
    if (to < 0) to = lines.length;
    const found = [];
    for (let i = from; i < to; i++) if (statusBullet.test(lines[i])) found.push(i);
    if (found.length !== 1) {
      failures.push(`${rel}:${(found[1] ?? from) + 1} ${found.length ? `more than one status line (also line ${found[0] + 1})` : 'no status line (- **Status:** …)'}; ${at} says ${row.status}`);
      continue;
    }
    if (!lines[found[0]].startsWith('- **Status:** ')) {
      failures.push(`${rel}:${found[0] + 1} the status line is not a \`- **Status:** \` bullet at column 0; ${at} says ${row.status}`);
      continue;
    }
    statuses++;
    const says = lines[found[0]].slice('- **Status:** '.length).match(STATUS_PATTERN)?.[0];
    if (!says) failures.push(`${rel}:${found[0] + 1} status line does not start with an icon and word of the legend; ${at} says ${row.status}`);
    else if (row.status && says !== row.status) failures.push(`${rel}:${found[0] + 1} status is ${says}, but ${at} says ${row.status}`);
  }
  // The third copy: the contract table of api/README.md. A row of the index that links a section (A2UI) is not compared:
  // the README's row for that file is the whole page's, which is not the extension.
  const readmeRel = path.join('docs', 'api', 'README.md');
  const readme = fs.existsSync(path.join(root, readmeRel)) ? readContractTable(fs.readFileSync(path.join(root, readmeRel), 'utf8')) : [];
  if (!readme.length) failures.push(`${readmeRel}:1 no contract table (| Page | What it is | Status |) found`);
  for (const bad of readme.filter((c) => c.malformed)) failures.push(`${readmeRel}:${bad.line} ${bad.malformed}`);
  for (const row of readme.length ? rows.filter((r) => r.page && !r.page.anchor) : []) {
    const copies = readme.filter((c) => c.file === row.page.file);
    const at = `${indexRel}:${row.line}`;
    if (!copies.length) failures.push(`${readmeRel}:1 no row for ${row.page.file}; ${at} says ${row.status}`);
    for (const copy of copies) {
      if (!copy.status) failures.push(`${readmeRel}:${copy.line} status does not start with an icon and word of the legend; ${at} says ${row.status}`);
      else if (row.status && copy.status !== row.status) failures.push(`${readmeRel}:${copy.line} status is ${copy.status}, but ${at} says ${row.status}`);
    }
  }
  for (const name of fs.readdirSync(apiDir).filter((f) => f.endsWith('.md') && f !== 'README.md' && f !== 'extensions.md')) {
    const head = visibleLines(fs.readFileSync(path.join(apiDir, name), 'utf8')).join('\n').split(/^## /m)[0];
    const declares = /^# A2A extension:|^- \*\*(?:URI|A2A extension):\*\* `https:\/\/[^`]*\/a2a\/extensions\//m.test(head);
    if (declares && !listed.has(name)) failures.push(`docs/api/${name}:1 an extension contract page that ${indexRel} does not list`);
  }
}

// The split of the two docs trees (ADR 0113): every file under .agents/docs/ pairs with the page at the
// same relative path under docs/, and each links the other. A pair with one side missing, or with a link
// only one way, is a page whose reader cannot reach the other half.
// Six files are agents' only, with no page under docs/, because they hold procedure and evidence rather than an
// answer (the scenarios' assertions, the invariants to check, and the four reference pages ADR 0116 moved out of
// CLAUDE.md). A new file under .agents/docs/ must either pair
// with a page for people or be named here, so the choice is made rather than forgotten.
const AGENT_ONLY = new Set([
  'scenarios.md',
  'invariants.md',
  'reference/layout.md',
  'reference/skills.md',
  'reference/development-agents.md',
  'reference/working-rules.md',
]);
const agentsDocs = path.join(root, '.agents', 'docs');
if (fs.existsSync(agentsDocs)) {
  for (const file of markdownFiles(agentsDocs)) {
    const rel = path.relative(agentsDocs, file).split(path.sep).join('/');
    const people = path.join(root, 'docs', rel);
    const relPeople = path.relative(root, people);
    const relAgents = path.relative(root, file);
    if (!fs.existsSync(people)) {
      if (!AGENT_ONLY.has(rel)) failures.push(`${relAgents}:1 has no page for people at ${relPeople} and is not in AGENT_ONLY`);
      continue;
    }
    const out = linksOut.get(file) ?? new Set();
    const back = linksOut.get(people) ?? new Set();
    if (!out.has(people)) failures.push(`${relAgents}:1 does not link its page for people (${relPeople})`);
    if (!back.has(file)) failures.push(`${relPeople}:1 does not link the agents' half (${relAgents})`);
    pairs++;
  }
}
// A tree with no pair at all — or no .agents/docs/ at all — would print "0 docs pairs checked" and pass: the count is
// asserted, not only printed.
if (pairs === 0) failures.push('.agents/docs:1 no pair checked: the agents\' pages pair with docs/, so at least one exists');

// Every crate documents itself: a directory under these roots with a Cargo.toml needs a
// README.md, updated in the same change as any change to its public API, environment
// variables or tests (CLAUDE.md, "Code").
const crateRoots = ['orchestrator/crates', 'orchestrator/bin'];
let crates = 0;
for (const crateRoot of crateRoots) {
  const dir = path.join(root, crateRoot);
  if (!fs.existsSync(dir)) continue;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const crateDir = path.join(dir, entry.name);
    if (!fs.existsSync(path.join(crateDir, 'Cargo.toml'))) continue;
    crates++;
    if (!fs.existsSync(path.join(crateDir, 'README.md'))) {
      failures.push(`${path.relative(root, crateDir)}: crate has a Cargo.toml but no README.md`);
    }
  }
}

console.log(`${diagrams} diagrams, ${links} relative links, ${anchors} anchors, ${images} image paths, ${crates} crate READMEs, ${statuses} extension statuses, ${pairs} docs pairs checked`);
if (failures.length) {
  console.error(failures.join('\n'));
  console.error(`${failures.length} problem(s)`);
  process.exit(1);
}
console.log('docs OK');
