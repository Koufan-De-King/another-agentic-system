# Vision: the system

What the system is meant to be, in the owner's words, and how far the code is from it. The summary below lists each requirement as built on the pinned real agent image, built on mocks, partly built, planned or not built. Everything built was proven on mocks, and the owner has not tried this state. Each capability ends with how far it is proven; [the evidence page](../.agents/docs/vision.md) pairs with this one and holds the proof, the history and the detail: what was run, where, at which commit and on which mocks.

> **Status: written 2026-10-01 from the owner's review of the build, brought up to date on 2026-10-03, with claims re-checked since (the latest on 2026-11-27).** The build order toward it is the [MVP](mvp.md); the decisions it needed are
> [ADR 0022](decisions/0022-platform-provisions-agents-system-discovers-them.md) to
> [ADR 0026](decisions/0026-agent-mentions-as-structured-references.md), all accepted, each with a dated status note; open questions 34, 35, 36 and 39 are closed. When each statement here was checked, against which commit and in which run: [the evidence page](../.agents/docs/vision.md#status-notes).

## Why this page exists

The owner tested the build of MVP steps 1 and 2: the orchestrator, the web chat, and adam-coder as
the only agent. Their verdict:

> "the adam part is not complete; the system part is not even 10% in the direction I thought it
> would be. The MVP is not ready."

What existed then (2026-10-01) was plumbing. The orchestrator spoke A2A to the agents listed in a static YAML
file (`AGENTS_FILE`), the web chat spoke AG-UI, a verification gate checked the work, and one
coding agent was wired in. It worked end to end, but it was a chat for testing one agent.

The system should be something else: **the person's whole environment, made known to agents.**
Which agents exist, which interface components the person's screen can show, which tools the person
has attached, which repositories they are working in. Agents should know all of it and use it.

> "The -system is not simply a chat for testing, it's a 'system'."

## The actors

```mermaid
flowchart LR
  accTitle: Flow: the actors
  P((Person)) --> W[Web UI<br/>defines the components]
  W -- AG-UI --> O[Orchestrator<br/>no AI, one event log]
  O -- A2A only --> A[Agents<br/>coder · researcher · browser · chat]
  Pl[Platform<br/>provisions A2A agents] -. registry: agent cards, releases, tags .-> O
  Pl -. hosts .-> A
  A -- MCP --> T[Tools<br/>GitHub · search · filesystem · …]
  W -. per-conversation MCP tools .-> O
  A -- push --> G[(git)]
```

- **The person** talks in the web UI, picks agents, mentions others, attaches tools, answers
  through components.
- **The web UI** owns the components (list, cards, choices, stepper, mermaid, web view, …) and
  describes them to the system. It knows nothing about any agent's internals.
- **The orchestrator** carries everything between the UI and agents and keeps the one event log
  ([ADR 0001](decisions/0001-rust-state-machine-on-postgres.md)). It has no model of its own.
  **It talks to agents only over A2A** ([ADR 0007](decisions/0007-protocol-only-dependencies.md)),
  and that stays true for everything on this page: every new capability is an optional A2A
  extension, detected from the agent card ([ADR 0008](decisions/0008-platform-integration-via-a2a-extension.md)
  pattern).
- **Agents** are A2A agents. Each does one kind of work well: coding, research, browsing, casual
  chat. adam-coder ([ADR 0014](decisions/0014-adam-coder-default-agent-over-a2a.md)) is the first.
- **The platform** (another-agentic-platform) provisions A2A agents and manages them: system prompt,
  configuration, revisions, promotion, tags. It is the registry the system reads. "The platform
  should not know about the UI normally, it just provisions A2A-capable Agents."
- **Tools** are MCP servers. Some belong to an agent; some the person attaches to a conversation.

## Requirement by requirement, 2026-10-03

"Built" means the code is on the branch and a scenario script or a test asserts it, on mocks. "Not built" is said with its reason. The proofs are the scenario scripts of [`dev/`](../dev/README.md#run-the-scenarios), run by CI, the Rust tests under [`orchestrator/crates/e2e/tests/`](../orchestrator/crates/e2e/tests/), and the web's Playwright specs under [`web/e2e/`](../web/e2e/), run against the web's own mock server. Which script and which run prove which row is in [the evidence page](../.agents/docs/vision.md#requirement-by-requirement-the-same-table-with-the-proof).

In short (the icons are the [legend of the reference](api/README.md#status-icons)):

- ✅ built · run against the pinned real agent image: requirements 3, 5, 7 and 9.
- 🧪 experimental · built on mocks: requirements 1, 2a, 2b, 4, 6 and 8.
- ⚠️ partial · requirement 3b, a person's own MCP server is built and its icon is not; requirement 4b, a real researcher, browser and coder in the football run.
- 🚧 planned · requirement 6b, a repository's devcontainer as its work environment, which waits on adam's own slice.
- ❌ not supported · requirement 2c, not built.

| # | What the owner asked for | State | Where |
|---|---|---|---|
| 1 | The platform is the agent registry: agents discovered live, no restart, releases from each card | 🧪 experimental · built against a mock of the contract, and the registry half against the platform's real registry in its CI; releases from a card only on mocks, because the platform's v0 has no release channels | [§1](#1-the-platform-is-the-agent-registry) |
| 2a | The UI defines its components; they are sent once at the start, again when a newer UI joins, and an agent can refetch them | 🧪 experimental · built | [§2](#2-rich-output-and-rich-input-through-components-the-agent-knows-about) |
| 2b | Rich answers: Choices (the smarter `ask_user`: a title, a description, typed questions, pictures, a free box, and from version 7 a yes or no, a number, a scale, a day and a list to put in order, and from version 8 a question that shows a picture, a diagram, cards, a chart or code with it), Cards, Mermaid, Image, combined in one answer; and an agent's **plan** as one checklist that updates in place, with a dropped state and notes, pinned in the panel | 🧪 experimental · built, catalog version 8; the five kinds of question, `show` and the plan are proven on the web's mock only, no adam-rs agent asks with them or sends a plan yet | [§2](#2-rich-output-and-rich-input-through-components-the-agent-knows-about) |
| 2c | List, Stepper, Agent suggestion, Skill request, Web view, Notification opt-in; rich input other than a choice | ❌ not supported · not built | [§2](#2-rich-output-and-rich-input-through-components-the-agent-knows-about) |
| 3 | MCP tools attached to a conversation from the UI, used by the agent, one icon per tool on its step | ✅ built · built for the servers a deployment lists, and run on the `chat` adam-agent of the pinned coder image with a scripted model | [§3](#3-tools-mcp-per-conversation-from-the-ui) |
| 3b | A person enters the URL of an MCP server of their own; the icon an upstream server offers | ⚠️ partial · built for the URL ([ADR 0046](decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), accepted 2026-10-11): the server, its sealed credentials, the page "My tool servers" and the relay, run against the pinned real agent image. **Not built:** the icon an upstream server offers (a person's server is drawn with the glyph of a tool) | [§3](#3-tools-mcp-per-conversation-from-the-ui) |
| 4 | Several agents in one message by mention; the composer autocompletes; the football example | 🧪 experimental · built, with mock agents asked | [§4](#4-several-agents-in-one-message-by-mention) |
| 4b | A real researcher, browser and coder in the football run; a planner agent | ⚠️ partial · partly built (2026-10-09): a browser agent exists ([ADR 0057](decisions/0057-a-browser-agent-an-adam-folder-with-obscura-as-its-sidecar.md)) and its screenshots are files, which reach the person who talks to the browser or the chat that calls it, not the person who mentions it; the football run still asks the three mocks by decision | [§4](#4-several-agents-in-one-message-by-mention) |
| 5 | Nested steps, collapsed, a little more per click, spinners, bounded log | ✅ built · built | [§5](#5-nested-steps) |
| 6 | Workspaces: several repositories, asking before a new one, ephemeral with none, GitHub through MCP, credentials per installation | 🧪 experimental · built in adam-coder; a job that pushes to two repositories is gated on the last only; the coder's checks are not published as GitHub check runs | [§6](#6-workspaces-what-the-system-expects-of-agents) |
| 6b | A repository's devcontainer is its work environment | 🚧 planned · the contract stands ([ADR 0028](decisions/0028-devcontainer-json-is-the-workspace-environment-contract.md), amended 2026-11-19): on Kubernetes the environment is a run pod of the repository's published image (adam ADR 0052, adam's own slice, not built yet and not this repository), and in this stack and on a desktop the tool does not appear | [§6](#6-workspaces-what-the-system-expects-of-agents) |
| 7 | Agents configured at run time, not compiled | ✅ built · built | [§7](#7-agents-configured-at-run-time-not-compiled) |
| 8 | Examples for several uses: a coder, a chat, a researcher, a browser | 🧪 experimental · built with a **mock browser**; the live researcher's real search is *unverified* | [§8](#8-examples-for-several-use-cases) |
| 9 | Streaming answers, thread titles | ✅ built · built | [§9](#9-after-the-first-review-what-the-owner-asked-for-on-2026-10-02) |

Added by the owner after the first review (2026-10-02) and built; each has its own ADR, and §9 says what each one leaves open. The full table, with the proof of every row, is in [the evidence page](../.agents/docs/vision.md#the-additions-after-the-first-review-the-same-table-with-the-proof).

| What | State | ADR |
|---|---|---|
| Write while the agent works: Send steers the running task, Stop & send cancels it and starts the next | 🧪 experimental · built; the adam-rs fix that makes a task read `working` from its claim is merged there but **not in the compose pin yet** | [0036](decisions/0036-sending-while-an-agent-works.md) |
| Fork a chat from any turn, edit a message into a branch | 🧪 experimental · built | [0029](decisions/0029-forking-a-thread-copies-its-log.md) |
| The person's own list of threads: Pinned, Chats and an Archived section in an order they keep, a fork nested under its parent, a three-dot menu on each row; deleting a thread erases it, and a thread that works is stopped first (asked 2026-10-03) | ⚠️ partial · built in the orchestrator and, since 2026-10-13, in the web, **except** dragging a row (not built) and, in the web only, the fork that is a draft until its first message (the orchestrator has it); both ADRs are *proposed*, the owner has not seen them; proven on mocks | [0042](decisions/0042-the-thread-list-is-the-owners.md), [0043](decisions/0043-deleting-a-thread-erases-it.md) |
| Files from agents reach the person (SVG, PNG, JSON), stored outside the log | 🧪 experimental · built | [0032](decisions/0032-files-from-agents-live-in-an-artifact-store.md) |
| Roles, an OAuth2 resource server behind oauth2-proxy | 🧪 experimental · built against a mock issuer | [0033](decisions/0033-the-orchestrator-is-an-oauth2-resource-server.md) |
| One YAML configuration, a model for the title and for a description of its own | 🧪 experimental · built | [0034](decisions/0034-one-yaml-configuration-secrets-by-reference.md), [0035](decisions/0035-utility-model-tasks.md) |
| A token gauge, LibreChat-like: the tokens of each model call from adam-rs to the log to the web, sub-agents counted apart (asked 2026-10-08) | 🧪 experimental · built on both sides: the orchestrator and the web here, the agents since the pin; proven on mocks, and the coder's greeting on the pinned image is asserted by a scenario that only Coder E2E runs | [0056](decisions/0056-token-usage-per-model-call.md) |
| The person adds MCP servers of their own from the web, with a token, a key or an OAuth sign-in, sees each one's status in words, connects an OAuth one after being shown the issuer, and attaches a ready one to a chat from the Tools menu (asked 2026-11-14: "LibreChat-grade"; the screen of ADR 0046) | 🧪 experimental · built in the web on its mock server (the **My tool servers** page, from the account menu for a holder of `tools.user.add`, and the picker); the orchestrator's side was built earlier on mocks; no live orchestrator, authorization server or MCP server was used, the chart does not yet render the feature's values, and the owner has not seen it | [0046](decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md) |
| The person reads what they used in a month on a page of their own: tokens per model, the sandbox time, a price on each line and a total that reads "at least" when a line has no price (asked 2026-11-14: "LibreChat-grade") | 🧪 experimental · built in the web on its mock server (the **Usage** page, from the account menu); no live orchestrator was read and the owner has not seen it | [0065](decisions/0065-a-usage-ledger-per-person.md) |
| Quote a message into the reply, copy a message as Markdown (its source text, as `text/plain`) and export a thread as a Markdown file, each as a client recipe so a second client does the same (wave 1 slice 6 of ADR 0067, 2026-11-14) | 🧪 experimental · built in the web, proven on the mock by [`docs/api/thread-markdown-v1.md`](api/thread-markdown-v1.md) (the mapping and its conformance vectors, each an export and the file it makes); not on a share link (no export route there: an API gap the page names); clipboard outside Chromium and the desktop app's download *unverified* | [0067](decisions/0067-the-plan-to-librechat-grade-and-the-client-agnostic-rule.md) |
| What "LibreChat-grade" still needs: attachments, a prompt library (**its API is built, and the page "My prompts" (`/prompts`: list, create, edit, delete, copy a shared prompt) on the web's mock only**: [ADR 0070](decisions/0070-a-persons-prompt-library.md), [`prompts-v1.md`](api/prompts-v1.md); the form that fills a prompt, the `/` menu and the sharing control are not), memory, an artifacts panel with live previews, speech, import of conversations, tags, temporary chats, `/` commands and French (asked 2026-11-14) | ⚠️ partial · **Not built**, except **search** (below) and **a theme the person chooses** (System, light or dark, one display preference of the device, no API: `web/README.md` "Theme", ADR 0011 amended 2026-11-14; proven on the mock in Chromium only); **search is built (slice 7a, 2026-11-15, the API: [ADR 0068](decisions/0068-a-person-searches-their-own-threads.md), proposed): `POST /api/search/threads` finds a person's own threads by the words of their titles, descriptions and messages (whole words by their start, accents folded; [`docs/api/thread-search-v1.md`](api/thread-search-v1.md) with vectors), through an index the store writes in the commit of the event, proven on mocks and, for Postgres, by the conformance suite and by CI, and a scenario against the stack; the web's box is built (slice 7b, 2026-11-15: under "New chat", its results in the list's place, the words marked from the contract's offsets, Ctrl or ⌘ with K; `web/DESIGN.md` "Search"; proven on the web's mock server in Chromium, on a desktop and a phone, with axe in both schemes, and not against a real orchestrator)**; the plan, its order and the rule that every one is implementable from `docs/api/` alone for a second client are [ADR 0067](decisions/0067-the-plan-to-librechat-grade-and-the-client-agnostic-rule.md), proposed | [0067](decisions/0067-the-plan-to-librechat-grade-and-the-client-agnostic-rule.md) |
| The prompt library's API (slices P1, P4 and the server half of P2, 2026-11-15, no web) | ⚠️ partial · **built** ([ADR 0070](decisions/0070-a-persons-prompt-library.md), proposed): `/api/prompts` saves a person's prompts with variables that are questions of the UI catalog, lists summaries, renders the text on the server from the person's answers (nothing is sent) and shares a prompt with roles under `prompts.share`, held by no role (the audience reads and renders it and never learns the author; `admin` has no bypass); [`docs/api/prompts-v1.md`](api/prompts-v1.md) with vectors that the Rust core and the web's mock server both pass; proven on mocks and, for Postgres, by the conformance suite and by CI. **Not built:** the form that fills a prompt and the `/` menu (P2's web, P3) and MCP prompts (P5) | [0070](decisions/0070-a-persons-prompt-library.md) |

## Capabilities

Each capability lists what was asked, what is built and how it is proven, and what is not built. Each section ends with one line on how far it is proven. "Slice" refers to the build order in the [MVP](mvp.md#the-new-build-order). The evidence — the scripts, the tests, the runs and their dates — is in [the evidence page](../.agents/docs/vision.md), under the same section names.

### 1. The platform is the agent registry

> another-agentic-platform "intend[s] to give a seam to manage (system prompt, configs, promote,
> tag, ...) multiple A2A dynamically, and -system should understand that."

**The rule:** the platform provisions A2A agents; the system discovers them and talks to them over
A2A. The platform never learns about the UI, the catalog or the chat. Management (editing a system
prompt, promoting a revision, tagging) happens in the platform; the system shows the result live.

Agents are discovered live from the platform's registry, with no restart, and a person may use a registry agent only where its audience allows. This is built and proven against a mock of the registry and, for the registry half, against the platform's real registry in the platform's own CI. A read of a deployed platform, releases from a real platform, a login beyond a bearer token and an explicit default-agent marker are not built.

**How far this is proven.** On mocks, and the registry half against the platform's own CI; nobody has read a deployed platform from here, and releases are read only from mocks. The run, its date and its log are in [the evidence page](../.agents/docs/vision.md#1-the-platform-is-the-agent-registry).

**Not built.**
- A read of a deployed platform, and releases from a real one. The platform is no longer design only, and its operator serves `agent-registry/v1`, read by this orchestrator in the platform's CI. `release-channels/v1` is not implemented by the platform's v0, whose registry publishes no releases, so releases are read only from mocks (open question 10 stays open).
- Authentication to the registry beyond a bearer token (open question 11).
- The file's agents come first and the first is the default; an explicit marker is open question 23.

### 2. Rich output and rich input, through components the agent knows about

> The goal is "to make the agent also aware of the user's environment, e.g know that a component in
> the UI is available".

> "The answer of the chat should be rich. The user input should also be rich. So the UI should
> define components, e.g. by key and params, then let the A2A seam know about them."

The owner wanted OpenUI at first; "we can redo their semantic here ourselves". The components the
owner listed, and where each stands:

| Component | What it does | Direction | State, 2026-10-03 |
|---|---|---|---|
| List | show the person a list | out | ❌ not supported · not built |
| Choices | ask up to 8 questions at once with a title, a description and typed options (radio buttons, check boxes, a searchable list, a deck of pictures, a typed answer; from version 7 a yes or no, a number, a scale, a day, a rank; from version 8 a question may show components of its surface); the smarter `ask_user` | in | 🧪 experimental · **built** (catalog version 2, widened in versions 5, 7 and 8) |
| Stepper | walk the person through steps | out and in | ❌ not supported · not built |
| Cards | show a list of cards | out | 🧪 experimental · **built** (version 3) |
| Web view | display a web rendering in the UI (e.g. an iframe) | out | ❌ not supported · not built: needs the Content-Security-Policy decision of question 38 |
| Agent suggestion | propose another agent or a group of agents | in (the person accepts) | ❌ not supported · not built |
| Skill request | ask for more skills | in (the person approves) | ❌ not supported · not built |
| Mermaid | display a mermaid graph | out | 🧪 experimental · **built** (version 3) |
| Image | place a picture at the start, middle or end of a text, or in a list | out | 🧪 experimental · **built** (version 4), for a file of the thread only: never a URL |
| Notification opt-in | ask at first open to be notified later about this chat, and tell the agent | in | ❌ not supported · not built; decided 2026-11-19 by [ADR 0077](decisions/0077-push-notifications-for-a-persons-runs.md): the opt-in is the client's own control and a setting per thread, not a catalog component, and the agent is not told (pushes come from the log only); in R1 |

And: **combine all of these** in one answer.

**The owner's decision (2026-10-01):** "since the components are not dynamic, their params only are,
then it's safe to send the UI components once at the beginning, then have a seam to refetch them,
like a tool. So that a chat across multiple UI versions can get the newest UI items."

The web defines its components in a catalog that the orchestrator sends once, sends again when a newer UI joins, and an agent can refetch. Choices, Cards, Mermaid and Image are built; List, Stepper, Web view, Agent suggestion, Skill request and Notification opt-in are not.

**How far this is proven.** Built on mocks: the coder asks with a form from the web's catalog, and the researcher answers with cards and a graph. Not proven: what a live model chooses to show, and the six components below. The scripts, the specs and their runs are in [the evidence page](../.agents/docs/vision.md#2-rich-output-and-rich-input-through-components-the-agent-knows-about).

**Not built.**
- The six components marked "not built" above, and rich input beyond Choices (a filled stepper, an accepted suggestion). Each is
  additive: it raises the catalog's version and is its own change to [`api/ui-catalog-v1.md`](api/ui-catalog-v1.md). They were not
  in the build order, which asked for one input and the output components needed to show a combined answer.
- What a live model chooses to show with these components is *unverified*: the scripts of the scenarios are ours.
- Open questions 37 (notifications) and 38 (web view, remote images in text, tool icons from a URL).

### 3. Tools (MCP) per conversation, from the UI

> "I can imagine how A2A does coding, another does web research, ... And if I wanna do casual chat,
> I might use each one of them, pass in MCP tools for e.g. web search, e.g. from the UI directly,
> and let the agent somehow use it."

A person attaches the servers a deployment lists to a conversation, and the orchestrator relays each call and keeps the credentials by reference. A person's own server (a URL of one's own, with its credentials sealed) is built too: a person who holds `tools.user.add` adds it, and attaches it to a conversation ([ADR 0046](decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md)). This section lists as not built an upstream server's icon and a per-role filter.

**How far this is proven.** The listed servers were run on the `chat` adam-agent of the pinned coder image with a scripted model; a person's own server was run there too, with its token, its refusals and its guard. Not proven: a live model's choice to call a relayed tool, and any icon from an upstream server. The scripts, the tests and the run are in [the evidence page](../.agents/docs/vision.md#3-tools-mcp-per-conversation-from-the-ui).

**Not built.**
- The icon an upstream server offers, and any icon at a URL: only `data:` icons from the configuration are shown, because a
  remote image can track the person (question 38).
- No per-role filter on who may attach which server (anyone with `thread.write` may, for the servers listed for the thread's agent).

### 4. Several agents in one message, by mention

> "Help me understand football in Europe from 2011 till 2019. @researcher first check for data from
> that period and @browser you look for pictures to illustrate this experiment. And then @coder will
> plot the whole thing."

A person mentions several agents in one message and the addressed agent coordinates them by calling `ask_agent`. It is built and proven with mock agents asked; a real browser, researcher and coder in the football run and a planner agent are not.

**How far this is proven.** On mocks: the owner's sentence runs as one scenario, with the chat's scripted model asking three mock agents. Not proven: a real browser agent in the football run, an asked agent's own work in the thread, a real model's choice to call `ask_agent`, and a planner agent or parallel agents. [The evidence page](../.agents/docs/vision.md#4-several-agents-in-one-message-by-mention) says why each.

### 5. Nested steps

> "Too many tool calls make the UI unreadable."

In one real thread, 7 messages produced 336 status events, 197 of them from OpenCode. "UI should
be cute, sober, but still rich."

An agent's tool calls and its sub-agents' work are drawn as a tree, collapsed below the first level, and a tool step opens onto its input and output. It is built; what a real OpenCode reports and the tree against the coder in containers are not proven.

**Not proven.** What a real OpenCode reports for its bash call, and the tree drawn by a browser against the coder in containers. The scripts, the tests and their runs are in [the evidence page](../.agents/docs/vision.md#5-nested-steps).

### 6. Workspaces (what the system expects of agents)

These are requirements on agents, adam-rs first. The system records them so that the gate, the UI
and the agents agree.

- A workspace holds **several repositories**, chosen by the person, and can grow later. The model
  **asks the person's permission** before pulling a new repository.
- A workspace **with no repository is ephemeral**: deleted when its use ends ([adam-rs #52](https://github.com/vymalo/another-adam-rs/issues/52),
  the scratch workspace).
- GitHub access goes through MCP (a GitHub MCP server, a filesystem MCP server). The trusted parts
  stay in a small server of our own: preparing the sandbox, the named-repository rule, and real check
  runs bound to the pushed commit, which the gate relies on
  ([ADR 0002](decisions/0002-verification-over-consensus.md),
  [ADR 0018](decisions/0018-verification-gate-and-rework-loop.md)).
- Credentials **per installation**: a GitHub App in one deployment, a personal access token in
  another. Today adam-coder takes one static `GITHUB_TOKEN`.
- git stays the artifact ([ADR 0003](decisions/0003-git-as-durable-state-ephemeral-workers.md)):
  what outlives a workspace is what was pushed.
- Where a workspace lives across workers was open question 24 (closed 2026-10-01: `shared` placement and one coder process by default).

Built in MVP slice 7: adam-coder starts with no repository, adds one only after the person says yes and reads GitHub over MCP with the credential of one installation. Slice 7b's devcontainer path was removed on 2026-11-19; the work-environment contract of ADR 0028 stands, and its implementation is adam's own slice, not built yet.

**How far this is proven.** Built in adam-coder and proven by the workspace and coder scenarios. Not proven: a GitHub App against github.com, the real `github-mcp-server`, and a live model's use of the consent tools. The notes by date — the work environment, its removal on 2026-11-19, and the pin's history — are in [the evidence page](../.agents/docs/vision.md#6-workspaces-what-the-system-expects-of-agents).

### 7. Agents configured at run time, not compiled

adam-rs's authoring layer is an `agent/` folder: `instructions.md`, `SKILL.md` skills, subagents,
`mcp.json`. adam-coder compiled it into the binary (`build.rs` and `include_agent!`); the parser
already had a run-time path (`adam-agent-fs`'s `Dir`, beside the embedded package), which adam-coder did not use.

> "We need to make the editing of .md and .json possible at runtime"

- System prompt, skills and MCP servers editable at run time; the embedded copy is the fallback.
- This is what the platform's `AgentConfig` (instructions, tool universes) would write for a hosted
  agent, so the two meet here.
- `adam-coder` moves from `crates/` to `bin/` in adam-rs.
- The coder should not push every chat toward code. It answered "hi" with "give me a repo". A name
  and a plain self-description are
  [adam-rs #55](https://github.com/vymalo/another-adam-rs/issues/55).
  **The gate honours it (2026-10-04).** The verification gate used to fail a coder chat that pushed nothing ("no pushed
  commit") and rework it twice, so a question or a demo ("plot an image in TypeScript and show it here") ended
  `Failed`. It now verifies only pushed work: an agent that finishes with no `branch` artifact gave an answer and the
  thread is `Done` ([ADR 0018](decisions/0018-verification-gate-and-rework-loop.md#status-note-2026-10-04-only-pushed-work-is-verified)).

adam-coder reads its `agent/` folder at startup, so an agent is a folder and a change needs a restart. It is built; how a live model follows the instructions is not proven.

**How far this is proven.** Built on the pinned coder image: a restarted coder on an edited folder answers differently, with no rebuild. Not proven: how a live model follows the instructions — the mocks prove that the folder reaches the model — and the folder is read at startup, not watched. The scripts are in [the evidence page](../.agents/docs/vision.md#7-agents-configured-at-run-time-not-compiled).

### 8. Examples for several use cases

compose and the live examples should run agents for several uses, not only a coder: a researcher,
a browser, a chat-only agent.

compose and the live examples run a coder, a chat and a researcher beside the mocks of the football example. It is built; the browser agent on a live page or model, a real search, the real model and a real GitHub are *unverified*.

**Not built, or not proven.** The browser agent on a live page or model ([ADR 0057](decisions/0057-a-browser-agent-an-adam-folder-with-obscura-as-its-sidecar.md): its scenarios read a local page on scripted models, and have not run yet; the chat calls it as its remote sub-agent only with `browser.chatSubagent` in the chart, `dev/compose.chat-browser.yaml` in compose). The live stack has not been run: the real search, the real model and a real GitHub are *unverified*, and the search server is covered by its own unit tests only; no scenario runs it. [The evidence page](../.agents/docs/vision.md#8-examples-for-several-use-cases) names the test.

### 9. After the first review: what the owner asked for on 2026-10-02

The owner's second round of feedback added requirements that the capabilities above do not cover. Each is an ADR and is built, except
where it says proposed; the table at the top lists the state of each, and [the evidence page](../.agents/docs/vision.md#9-after-the-first-review-what-the-owner-asked-for-on-2026-10-02) lists its proof.

The second round added sending while an agent works, forking and editing, files, roles, who the person is to an agent, one YAML configuration with utility models, streaming and titles, token usage and an access tier for each message.

- **Sending while an agent works** ([ADR 0036](decisions/0036-sending-while-an-agent-works.md)). "While an agent is working, it should also
  be possible for a human to send a message … e.g. 'you were wrong since line #1'." **Send** goes into the running task and is read at
  its next step (`steer/v1`, for an agent whose card lists it; any other agent gets the message after the turn), **Stop & send** cancels the task and
  starts the next job with the text. Open question 33 (a follow-up sent as the task completes) is closed by it. *Unverified* by a scenario: a steer sent during an agent's first model call.
- **Forking and editing** ([ADR 0029](decisions/0029-forking-a-thread-copies-its-log.md)). A fork is a new thread that starts with the parent's
  events up to a cut; its agent is told the conversation as a transcript; an edit is a fork with the new message, drawn as `‹ 1/2 ›`. A fork of a coding thread
  does not inherit the parent's workspace (open question 40).
- **Files** ([ADR 0032](decisions/0032-files-from-agents-live-in-an-artifact-store.md)). A file an agent makes goes to an artifact store behind a port (a
  directory or S3), the log keeps a reference, and the owner is served the bytes (an SVG sanitized, another user's request a 404). A thread's delete erases its files
  with it ([ADR 0043](decisions/0043-deleting-a-thread-erases-it.md), built, proposed); a time limit and quotas do not exist (open question 46).
- **Roles** ([ADR 0033](decisions/0033-the-orchestrator-is-an-oauth2-resource-server.md)). The orchestrator is an OAuth2 resource server; roles map to permissions;
  nobody reads another person's thread, an administrator included ([ADR 0039](decisions/0039-nobody-reads-another-persons-thread.md), which reversed ADR 0033's "administrators read every thread"); `GET /api/me` tells the web what to draw. The dev stack runs a real oauth2-proxy and a mock issuer;
  a real identity provider is *unverified*.
- **The agent does not know who the person is** (accepted 2026-11-24, [ADR 0064](decisions/0064-the-person-reaches-the-agent-and-links-their-github.md)). An agent is called with one static bearer and a message that names no person, so a coder offered to many people at once would work on any repository its GitHub App is installed on. The decision: an optional extension `identity/v1` (a signed assertion of who the person is), people linking their GitHub account in the orchestrator, and the coder checking the person's access before it touches a repository. Nothing is built; tenancy beyond roles stays missing until it is (open questions 85 to 89).
- **One YAML configuration and utility models** ([ADR 0034](decisions/0034-one-yaml-configuration-secrets-by-reference.md),
  [ADR 0035](decisions/0035-utility-model-tasks.md)). Secrets by reference, an endpoint and a prompt for the thread's title and its description each,
  and the title in the conversation's language. Hot reload of the file is not built (question 43).
- **Streaming and titles** ([ADR 0027](decisions/0027-live-text-relayed-not-stored.md)): the words show as they are written; the log keeps the final text once.
- **Token usage** ([ADR 0056](decisions/0056-token-usage-per-model-call.md), asked on 2026-10-08: "a token gauge (LibreChat-like ring): usage per model
  call from adam-rs, to the orchestrator's log, to the web; sub-agents counted apart"). An agent that lists `usage/v1` reports each model call and
  keeps its task's totals; the log has `model_usage` (attributed to the agent, a sub-agent step or an asked agent) and `model_usage_total`, and the
  web draws a ring beside Send that fills with how full the context of the agent's last call is, its details the thread's tokens per model and per
  agent. Since the pin, the coder, the chat and the researcher report it too. The orchestrator's own title and description calls are not counted. Since 2026-10-27 the totals can also carry the time a run's commands used in a pod (`sandbox`, [`api/usage-v1.md`](api/usage-v1.md) section 5): logged and projected, proven on mocks, drawn by no screen and read by no limit yet. Since 2026-10-27 a **ledger per person** keeps what each person used (tokens by provider and model, the sandbox time), per task and UTC month, beyond the life of the thread ([ADR 0065](decisions/0065-a-usage-ledger-per-person.md), proposed): its write side, port, adapters and backfill are built, and since 2026-10-28 so are the price table (`usage.prices`, exact decimals, a line with no price said so and never counted as free), `GET /api/me/usage` (a person's own month, priced, with a total that says whether it is complete) and the retention sweep (`usage.retentionMonths`, 24 by default); proven on mocks and, for Postgres, by the conformance suite and by CI, and since 2026-11-14 the web draws the answer as the **Usage** page (`/usage`, from the account menu; proven on the web's mock server only).
- **An access tier for each message** (proposed 2026-10-11; the orchestrator and the web are built against mocks, adam's coder lists it and keeps to it, and a scenario proves the halves together, unrun until CI has run it; [ADR 0061](decisions/0061-the-person-picks-an-access-tier-for-each-message-the-agent-keeps-to-it.md), [`api/access-tier-v1.md`](api/access-tier-v1.md)). The owner: "the agent should be fully autonomous, and its permissions should be as easy as eating chips", with a control for the user over the tier (`plan`, `edits`, `auto`, `bypass`) and no permissions passed down to children. An optional extension an agent lists in its card; the web shows a chip only for such an agent, and an agent without it (kagent) is unchanged.

### Not proven

The same list stands behind every "built" above:

- **Live services.** No model, GitHub.com, GitHub App, search provider, identity provider or platform was used; every scenario runs on mocks. Where a
  claim depends on a live service, the section says *unverified*.
- **The owner has not tried this state.** The verdict of 2026-10-01 stands until they do.
- **The database backups.** The chart can back the database up to S3 ([ADR 0041](decisions/0041-deployed-with-helm-on-kubernetes-secrets-by-externalsecret.md), amended 2026-10-17; off by default): proven on renders and CRD schemas, and by a kind end-to-end (the plugin, a RustFS, a base backup, WAL and a restore that returns a seeded thread), which **passed in CI**. Not proven until the owner restores a backup on netcup: no plugin, bucket or restore has run there.
- **The web against the real stack.** Playwright runs Chromium against the web's mock server; the scenario scripts run against the real
  orchestrator without a browser. No test drives the real web against the compose stack; `system.yml` drives the real web in Chromium
  against the real orchestrator on Postgres, with fake agents.
- **CI.** The scenarios are run by the `Coder E2E` workflow. Several were written where no container could start, and say so in
  [`dev/README.md`](../dev/README.md); this page does not claim a green run that no one saw. The run, its commit and its
  date for every scenario of `dev/e2e-all.sh`, and for the split, browser-auth, provisioner and chat-browser stacks, are in
  [the evidence page](../.agents/docs/vision.md#not-proven-the-runs).

## A message, end to end

How a conversation looks now that capabilities 1 to 5 are built (the pieces are asserted by the scenarios of `dev/`, whose
assertions are in [the evidence page](../.agents/docs/vision.md), not this whole sequence in one run, and `Registry` is a mock). The catalog goes once at the start; a newer UI resends
it; an agent can refetch it; an agent answers with a component; the person answers through it; a mention brings in a second
agent, which the addressed agent asks.

```mermaid
sequenceDiagram
  accTitle: Interaction: a message, end to end
  accDescr: A sequence diagram, between Person, Web UI, Orchestrator, Registry (platform), Addressed agent, Mentioned agent.
  actor P as Person
  participant W as Web UI
  participant O as Orchestrator
  participant R as Registry (platform)
  participant A as Addressed agent
  participant B as Mentioned agent
  W->>O: GET agents
  O->>R: list agent cards
  R-->>O: cards, releases, tags
  O-->>W: agents (for the picker and mentions)
  P->>W: first message, picks an agent
  W->>O: run with catalog id, version and components
  O->>O: record ui_catalog in the log
  O->>A: A2A message, catalog inline (card lists the catalog extension)
  A->>A: turn components into model tools
  A-->>O: A2UI surface with Choices (5 questions)
  O-->>W: a2ui-surface activity
  W-->>P: radio lists
  P->>W: answers
  W->>O: action with the chosen values
  O->>A: action on the same task, as the person's answer
  Note over W,O: later, the person opens the chat in a newer UI
  W->>O: run with a new catalog version
  O->>A: next message carries the new catalog inline
  A->>O: refetch the catalog (tool call)
  O-->>A: current catalog
  P->>W: "@browser find pictures" (picked from autocomplete)
  W->>O: run, text plus mention reference (agent id, card URL)
  O->>A: A2A message with the mention reference
  A->>O: ask_agent for the mentioned agent (ADR 0026, option A)
  O->>B: A2A task, nested under A
  B-->>O: status with source path, artifacts
  O-->>W: steps nested under A, then B's result
```

## A workspace

```mermaid
stateDiagram-v2
  accTitle: Lifecycle: a workspace
  [*] --> Ephemeral: work starts with no repository
  [*] --> RepoBacked: the person names a repository
  Ephemeral --> AskFirst: the work needs a repository
  AskFirst --> RepoBacked: the person agrees, the repository is pulled
  AskFirst --> Ephemeral: refused, nothing is pulled
  RepoBacked --> AskMore: the model wants another repository
  AskMore --> RepoBacked: agreed (pulled) or refused (unchanged)
  Ephemeral --> Deleted: use ends, nothing published
  RepoBacked --> Released: use ends, pushed branches remain
  Deleted --> [*]
  Released --> [*]
```

An ephemeral workspace's work is lost when it ends unless it was published first; the agent says so.
A repository-backed workspace keeps only what was pushed (ADR 0003). The workspace grows only
through the permission step.

## What does not change

- **Protocols only** ([ADR 0007](decisions/0007-protocol-only-dependencies.md)). Agents are A2A,
  tools are MCP, the UI speaks AG-UI and A2UI. Every new convenience is an optional extension that
  plain A2A agents can ignore.
- **No platform state here** ([ADR 0008](decisions/0008-platform-integration-via-a2a-extension.md)).
  Registry data is read live.
- **One event log** ([ADR 0001](decisions/0001-rust-state-machine-on-postgres.md)). The catalog a
  thread saw, the tools attached to it and the mentions in it are events.
- **Verification over consensus, git is the artifact**
  ([ADR 0002](decisions/0002-verification-over-consensus.md),
  [ADR 0003](decisions/0003-git-as-durable-state-ephemeral-workers.md)).

## The evidence behind this page

What was run, where, at which commit, on which mocks, and what is *verified* or *unverified*: [the evidence page](../.agents/docs/vision.md). It is not published; this page is.

<!-- proof of ANR-1682: a docs-only change must not start the heavy jobs. -->
