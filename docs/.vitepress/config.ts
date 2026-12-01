import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, posix } from "node:path";
import { fileURLToPath } from "node:url";
import { slug as githubSlug } from "github-slugger";
import { defineMd3Config } from "@vaam-apps/vitepress-md3/config";
import { useSidebar } from "vitepress-openapi";
import llmstxt from "vitepress-plugin-llms";
import { groupIconMdPlugin, groupIconVitePlugin } from "vitepress-plugin-group-icons";
import { DEFAULT_BASE, rewriteDocLinks } from "./openapi/shared";
import { loadSpec } from "./openapi/spec";
import { llmsSidebar } from "./llms";
import { readExtensionIndex } from "./extension-index.mjs";
import { inDepth } from "./theme/in-depth";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");

// Files the build writes into the site beside the pages (buildEnd below), so docs/public/ has no copy of them: a relative link
// to one is served, not the file on GitHub. The path is relative to docs/.
const GENERATED_SERVED = new Set(["api/chat-api.yaml"]);

// The label of a page in the sidebar: `sidebarTitle` of its front matter if it has one, else its first heading,
// else the fallback. VitePress 1.6.4 has no key for it (verified 2026-11-27 in vitepress/dist/client/theme-default/
// support/sidebar.js: a sidebar item is the `text` the config gives), and `title` would change the page's <title>.
// The heading and the <title> stay as written; STRUCTURE.md "Writing pages" says the rule and the limit.
const LABEL_MAX = 40;
const labelled: { file: string; text: string }[] = [];
function label(file: string, fallback: string, override?: string) {
  const src = readFileSync(file, "utf8");
  const fm = src.match(/^---\r?\n([\s\S]*?)\r?\n---/)?.[1];
  const own = fm?.match(/^sidebarTitle:\s*(?:"([^"]*)"|'([^']*)'|(.+?))\s*$/m);
  const text = (override ?? own?.[1] ?? own?.[2] ?? own?.[3] ?? src.replace(/^---[\s\S]*?\n---/, "").match(/^# (.+)$/m)?.[1] ?? fallback).replace(/`/g, "");
  labelled.push({ file, text });
  return text;
}

// The sidebar of a folder: every page in it, labelled by its sidebarTitle or its first heading.
function pages(dir: string, skip: string[] = []) {
  return readdirSync(join(root, dir))
    .filter((f) => f.endsWith(".md") && f !== "README.md" && !skip.includes(f))
    .sort()
    .map((f) => ({ text: label(join(root, dir, f), f.replace(/\.md$/, "")), link: `/${dir}/${f.replace(/\.md$/, "")}` }));
}

// A page of docs/ by its path without the extension, labelled by its sidebarTitle or its first heading.
function page(path: string, text?: string) {
  return { text: label(join(root, `${path}.md`), path, text), link: `/${path}` };
}

// A group of pages, shown only when it holds one: an empty group is not drawn.
type SidebarItem = { text: string; link?: string; collapsed?: boolean; items?: SidebarItem[] };
function group(text: string, items: SidebarItem[], collapsed = true) {
  return { text, collapsed, items };
}

// Reference > API: the one place to add a page. Every file of docs/api/ is in exactly one of the three
// Reference arrays below (the build throws on one that is in none), so a new page is one name in one array.
// The chat API's own pages (reference.md, and the tags/ and operations/ routes below it) are rendered from
// api/chat-api.yaml by vitepress-openapi.
const referencePage = { text: "Chat API reference", link: "/api/reference" };
const apiPages: { text: string; link: string }[] = [
  { text: "API index", link: "/api/" },
  ...["attachments", "history", "memory-v1", "message-text-v1", "missions-v1", "notifications-v1", "projects-v1", "prompts-v1", "signed-tool-requests-v1", "teams-v1", "thread-markdown-v1", "thread-search-v1", "webhooks", "windows-v1"].map((f) => page(`api/${f}`)),
];
// The operations of the chat API, one page each under /api/operations/: dynamic routes, so not files the guard reads.
const chatApiOperations: SidebarItem = {
  text: "Chat API operations",
  collapsed: true,
  items: useSidebar({ spec: loadSpec(), linkPrefix: "/api/operations/", tagLinkPrefix: "/api/tags/" }).generateSidebarGroups(),
};
// Reference > Extensions: only the extensions. The index first, then each contract page its table links, in the table's
// order (a page that two rows share is listed once), then the AG-UI binding and A2UI, which is a section of that page.
// The pages and their order come from the table itself (extension-index.mjs), so a new row is a new sidebar entry;
// tools/docs-check holds each page's status to its row.
const AGUI = "agui";
const contractPages = [...new Set(readExtensionIndex(readFileSync(join(root, "api", "extensions.md"), "utf8")).flatMap((r) => (r.page ? [r.page.file.replace(/\.md$/, "")] : [])))].filter((f) => f !== AGUI);
const extensionPages = [
  ...["extensions", ...contractPages].map((f) => page(`api/${f}`)),
  page(`api/${AGUI}`, "AG-UI binding"),
  { text: "A2UI (generative UI)", link: `/api/${AGUI}#a2ui-generative-ui` },
];
// Reference > Configuration: what an operator sets or a deployment must honour.
const configurationPages = ["config", "client-version", "model-injector"].map((f) => page(`api/${f}`));

// Every page of docs/api/ must be placed: a page in none of the groups would be on the site and in no sidebar.
{
  const placed = new Set([referencePage, ...apiPages, ...extensionPages, ...configurationPages].map((p) => p.link.replace(/^\/api\/?|#.*$/g, "")));
  const missing = readdirSync(join(root, "api"))
    .filter((f) => f.endsWith(".md") && f !== "README.md")
    .filter((f) => !placed.has(f.replace(/\.md$/, "")));
  if (missing.length) throw new Error(`docs/api pages in no sidebar group: ${missing.join(", ")}; add them to apiPages, extensionPages or configurationPages in .vitepress/config.ts`);
}

// The shared section structure: see STRUCTURE.md. The platform's and adam-rs's sites use the same one.
// Guides and Reference hold fixed groups; a group with no page is left out until it has one.
const withPages = (g: { items: unknown[] }) => g.items.length > 0;
const section = (text: string, groups: ReturnType<typeof group>[], collapsed = true) => ({ text, collapsed, items: groups.filter(withPages) });
const sidebar = [
  {
    text: "Overview",
    items: [
      page("vision", "Vision"),
      page("reference/status", "Status"),
      page("mvp", "MVP and build order"),
      page("lessons-from-agent-canvas", "Lessons as requirements"),
      page("open-questions", "Open questions"),
      group("Plans and checks", [page("vendor-check-2026-11-24", "Vendor check")]),
    ],
  },
  { text: "Get started", items: [page("getting-started", "Run it locally")] },
  // Guides: one task per page. A group with no page is not drawn.
  section("Guides", [
    group("Deploy", [page("guides/deploy")]),
    group("Operate", [
      page("guides/operate/backup-and-restore"),
      page("guides/operate/scale-the-database"),
      page("guides/operate/rate-limit"),
      page("guides/operate/upgrade-a-release"),
      page("guides/operate/logs-and-traces"),
      page("guides/operate/troubleshoot"),
    ]),
    group("Use", []),
    group("Extend", []),
  ]),
  section("Reference", [
    group("API", [referencePage, chatApiOperations, ...apiPages]),
    group("Extensions", extensionPages),
    group("Configuration", configurationPages),
    group("Errors", []),
  ]),
  { text: "Architecture", items: [page("concepts", "Concepts"), page("architecture", "Architecture"), page("orchestrator", "Orchestrator")] },
  { text: "Decisions", collapsed: true, items: [{ text: "ADR index", link: "/decisions/" }, ...pages("decisions", ["index.md"])] },
  { text: "Contributing", items: [page("contributing", "How to contribute"), page("writing-docs", "Writing docs"), page("security", "Security policy"), page("roadmap", "Roadmap")] },
].filter((s) => s.items.length > 0);

// No label of a page is longer than LABEL_MAX: a longer one wraps in the sidebar. Give the page a `sidebarTitle`.
// The operations of the chat API are not files: their titles are the spec's summaries (ANR-1083), so they are not read here.
{
  const long = labelled.filter((l) => l.text.length > LABEL_MAX);
  if (long.length) throw new Error(`sidebar labels over ${LABEL_MAX} characters; add a \`sidebarTitle\` to the front matter: ${long.map((l) => `${l.file.replace(root + "/", "")} (${l.text.length})`).join(", ")}`);
}

// Prose writes <agent> or <ThreadShare> meaning a placeholder; Vue would read it as a component and fail the build.
// Only real HTML elements pass through, everything else is shown as the text it is.
// The API pages (api/reference.md, api/tags/, api/operations/) also use `script` and the components of vitepress-openapi:
// those are allowed there and nowhere else.
const API_ONLY = ["script", "oaspec", "oaoperation"];
const isApiPage = (relativePath = "") => /^api\/(reference\.md|tags\/|operations\/)/.test(relativePath);
const HTML = new Set(
  "a abbr blockquote br code details dd div dl dt em figcaption figure h1 h2 h3 h4 h5 h6 hr i img kbd li ol p picture pre small source span strong sub summary sup table tbody td tfoot th thead tr u ul video".split(" "),
);
export function escapeUnknownTags(md: any) {
  // `{{` is a Vue expression to the compiler; the docs mean the characters.
  const render = md.render.bind(md);
  md.render = (src: string, env: unknown) => render(src, env).replace(/\{\{/g, "&#123;&#123;");
  for (const rule of ["html_inline", "html_block"]) {
    const original = md.renderer.rules[rule];
    md.renderer.rules[rule] = (tokens: any, i: number, ...rest: any[]) => {
      const env = rest[1] as { relativePath?: string } | undefined;
      const content: string = tokens[i].content;
      const tags = [...content.matchAll(/<\/?([A-Za-z][\w-]*)/g)].map((m) => m[1].toLowerCase());
      const wellFormed = /^\s*(<\/?[A-Za-z][\w-]*(\s+[\w:-]+(="[^"]*")?)*\s*\/?>\s*)+$/.test(content) || tokens[i].type === "html_block";
      if (wellFormed && tags.every((t) => HTML.has(t) || (API_ONLY.includes(t) && isApiPage(env?.relativePath)))) return original(tokens, i, ...rest);
      return md.utils.escapeHtml(content).replace(/\{\{/g, "&#123;&#123;");
    };
  }
}

// A relative link that leaves docs/ (or names a file of docs/ that is not a page: json, yaml, a page of examples/) is
// the file on GitHub, not a page of the site; a link to a folder's README.md is that folder's index page. tools/docs-check
// resolves the links as written, against the repository.
const REPO = "https://github.com/vymalo/another-agentic-system";
export function repoLinks(md: any) {
  md.core.ruler.push("repo-links", (state: any) => {
    // Dynamic routes (api/operations/) have no relativePath and no relative links; one that has a link to resolve fails.
    const rel: string | undefined = state.env?.relativePath;
    for (const block of state.tokens)
      for (const t of block.children ?? [])
        if (t.type === "link_open") {
          const href = t.attrGet("href");
          if (!href || href.startsWith("#") || href.startsWith("/") || /^[a-z][a-z0-9+.-]*:/i.test(href)) continue;
          if (!rel) throw new Error(`repoLinks: ${href} on a page with no relativePath cannot be resolved`);
          const [, path, rest = ""] = href.match(/^([^#?]*)(.*)$/)!;
          const resolved = posix.normalize(posix.join(posix.dirname(rel), decodeURI(path)));
          const outside = resolved === ".." || resolved.startsWith("../");
          const ext = posix.extname(resolved);
          const isFile = ext !== "" && !path.endsWith("/");
          const inExamples = /(^|\/)examples(\/|$)/.test(resolved);
          const served = !outside && (GENERATED_SERVED.has(resolved) || existsSync(join(root, "public", resolved)));
          if (outside || inExamples || (isFile && ext !== ".md" && !served)) {
            const repoPath = (outside ? posix.normalize(resolved.replace(/^\.\.\//, "")) : `docs/${resolved}`).replace(/\/$/, "");
            if (repoPath === ".." || repoPath.startsWith("../")) throw new Error(`repoLinks: ${href} in ${rel} leaves the repository`);
            if (repoPath === "" || repoPath === ".") {
              t.attrSet("href", `${REPO}/tree/main${rest}`);
              continue;
            }
            let dir = !isFile;
            try {
              dir = statSync(join(root, "..", repoPath)).isDirectory();
            } catch {
              // not on disk (a generated file): the extension's guess stands
            }
            t.attrSet("href", `${REPO}/${dir ? "tree" : "blob"}/main/${encodeURI(repoPath)}${rest}`);
            continue;
          }
          t.attrSet("href", href.replace(/(^|\/)README\.md(?=#|\?|$)/, "$1index.md"));
        }
  });
}

export default defineMd3Config({
  title: "another-agentic-system",
  description: "A protocol-agnostic orchestration layer for multi-agent work.",
  base: process.env.DOCS_BASE ?? DEFAULT_BASE,
  cleanUrls: true,
  rewrites: { "api/README.md": "api/index.md" },
  // The chat API's machine-readable form, llms.txt links it: api/chat-api.yaml with its relative links rewritten as the pages
  // of the API are (rewriteDocLinks), written into the built site. Nothing is committed under docs/public/, so it cannot go stale;
  // check-api-pages.mjs compares the built file with the source.
  buildEnd(siteConfig) {
    const out = join(siteConfig.outDir, "api", "chat-api.yaml");
    mkdirSync(dirname(out), { recursive: true });
    writeFileSync(out, rewriteDocLinks(readFileSync(join(root, "api", "chat-api.yaml"), "utf8"), siteConfig.site.base));
  },
  // Each operation and tag page has its own title, from the route's pageTitle.
  transformPageData(pageData) {
    const title = pageData.params?.pageTitle;
    if (typeof title === "string" && title) pageData.title = title;
  },
  // tester-note.md is a draft for the owner: it stays in the repository and is not on the site.
  srcExclude: ["**/node_modules/**", "**/examples/**", "tester-note.md"],
  themeConfig: {
    md3: { style: "expressive", seed: "#0f766e" },
    nav: [
      { text: "Vision", link: "/vision" },
      { text: "Architecture", link: "/architecture" },
      { text: "API", link: "/api/" },
      { text: "Decisions", link: "/decisions/" },
    ],
    sidebar,
    search: { provider: "local" },
    socialLinks: [{ icon: "github", link: "https://github.com/vymalo/another-agentic-system" }],
  },
  // Heading ids are GitHub's (github-slugger), so a link to #a-heading works on the site and on github.com (STRUCTURE.md). markdown-it-anchor adds -1, -2 to a repeat, as GitHub does.
  markdown: { anchor: { slugify: githubSlug }, headers: { slugify: githubSlug }, toc: { slugify: githubSlug }, config: (md) => { md.use(inDepth); escapeUnknownTags(md); md.use(groupIconMdPlugin); repoLinks(md); }, attrs: { disable: true } },
  // llms.txt, llms-full.txt and a .md per page, for agents that read the docs (ANR-1088, STRUCTURE.md).
  vite: {
    plugins: [
      // Icons of titled fences and code-group tabs; names from the bundled sets only, so nothing is fetched (never a URL icon).
      groupIconVitePlugin({ customIcon: { terminal: "vscode-icons:file-type-shell", sh: "vscode-icons:file-type-shell", docker: "logos:docker-icon", compose: "logos:docker-icon", helm: "vscode-icons:file-type-helm", kubectl: "logos:kubernetes", kubernetes: "logos:kubernetes", cargo: "vscode-icons:file-type-cargo", rust: "vscode-icons:file-type-rust" } }),
      llmstxt({
        title: "another-agentic-system",
        description: "A protocol-agnostic orchestration layer for multi-agent work: a chat surface and a stateless orchestrator over one Postgres event log.",
        details: "The chat API's machine-readable form is the OpenAPI file [chat-api.yaml](" + (process.env.DOCS_BASE ?? DEFAULT_BASE) + "api/chat-api.yaml).",
        ignoreFiles: ["api/reference.md", "api/operations/*", "api/tags/*", "tester-note.md"],
        injectLLMHint: false,
        sidebar: (s) => llmsSidebar(s as never) as never,
      }),
    ],
  },
});
