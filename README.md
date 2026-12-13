# Alejandría

**A local, private memory for multi-agent software work.** Coding agents (Claude Code, Codex, Antigravity and
others) record what they did, and the next agent picks up the work without you having to explain it again.

[![CI](https://github.com/Calandagan/Alejandria/actions/workflows/ci.yml/badge.svg)](https://github.com/Calandagan/Alejandria/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
![Status: in development](https://img.shields.io/badge/status-in%20development-orange)
![Milestone 2 of 3: in progress](https://img.shields.io/badge/milestone-2%20of%203%20in%20progress-blue)
![Rust](https://img.shields.io/badge/Rust-2024-black?logo=rust)

> **Status:** active development. Milestone 1 (the pilot) is complete and in daily use; most of Milestone 2
> (history reconstruction, parallel scribe jobs, OpenCode and Antigravity readers) is implemented, with
> stabilization and remaining Milestone 2 items in progress. Interfaces may still change. See [Roadmap](#roadmap).

---

## Contents

- [The problem](#the-problem)
- [The proposed solution](#the-proposed-solution)
- [How it works](#how-it-works)
- [Design principles](#design-principles)
- [Preliminary results](#preliminary-results)
- [How it was built](#how-it-was-built)
- [Roadmap](#roadmap)
- [Getting started](#getting-started)
- [A note on language](#a-note-on-language)
- [License](#license)

---

## The problem

Many developers now split one project across several AI coding agents: Claude Code for one task, Codex for
another, Antigravity or OpenCode for a third. Each agent starts with no memory of the others.

Today the continuity lives in the developer's head and in handwritten handoffs. That breaks down in practice:

- **Handoffs go stale.** A handoff written weeks ago describes a project that no longer exists. The next
  agent has to cross-check it against the code and the logs to rebuild the real state.
- **"What was tested" gets lost.** An agent says "all tests pass". Did they run? Which ones, in which folder,
  on which branch? A summary does not keep that evidence.
- **Work lands in different places.** Main checkout, worktrees, branches, uncommitted changes. The next agent
  has to find where the last change actually is.
- **Repository docs are not enough.** `README`, `AGENTS.md` and architecture notes describe the project, not
  the last session: what was decided, why, and what is still pending.
- **You become the relay.** You re-explain the same context to every new session, and every gap in your
  explanation costs time and tokens.

## The proposed solution

Alejandría is a **local documentation library with an [MCP](https://modelcontextprotocol.io) server**. It adds a
layer on top of each repository's own docs, and never writes into the repositories.

1. **At the start of a session**, an agent calls `donde_quedamos` ("where we left off"). In one short answer,
   under about 1,500 tokens, it gets:
   - the project's card;
   - the last changes: who made them, what, why, where, and what was tested;
   - what is still pending, the latest half-finished ideas, and any warnings;
   - which components have a page of their own, readable with `leer`.
2. **At the end of a session**, the agent calls `registrar_acta` to file a **session record**: what it did,
   why, how it verified it, and what is pending. The record shows up immediately as "pending processing".
3. **In the background**, the **watcher** keeps a filtered copy of every agent conversation and re-reads the
   project documents.
4. **The scribe**, a small LLM run through a command-line tool, turns each session record into a **change
   entry**:
   - every statement must cite a source: the conversation, the git diff or a document;
   - a validator (the "notary") rejects entries with uncited claims;
   - the change entry keeps the difference between *verified* test runs, found in the conversation, and
     *declared* ones, which the agent only claimed.
5. **A local web page** shows each project's timeline, entries, conversations and search. It also shows the
   ideas board, the decisions and the component pages, and lets a person change an idea's state or mark an
   idea or the project card as reviewed. Those are the only writes the page makes, and each one only accepts a
   form sent from the page itself.

The next agent, whatever tool it runs in, reads all of this through the same MCP tools.

## How it works

```mermaid
flowchart TB
    A["Coding agents<br/>Claude Code · Codex · Antigravity"]

    subgraph X["Alejandría: one Rust binary, listening on 127.0.0.1 only"]
        MCP["MCP server"]
        WEB["Web UI"]
        W["Watcher"]
        S["Scribe + notary"]
        LIB[("Library<br/>Markdown + git")]
        IDX[("Index<br/>SQLite FTS5")]
    end

    T[("Agent transcripts and<br/>project repositories<br/>(read-only)")]
    LLM[["Small CLI model<br/>e.g. Claude Haiku"]]

    A <-->|"donde_quedamos · registrar_acta<br/>buscar · leer"| MCP
    MCP -->|session records| LIB
    T --> W
    W -->|filtered copies| LIB
    LIB --> S
    S <-->|record + conversation + diff<br/>→ cited change entry| LLM
    S -->|change entries| LIB
    LIB --> IDX
    IDX --> MCP
    IDX --> WEB
```

### MCP tools

The tool names are in Spanish (see [A note on language](#a-note-on-language)).

| Tool | What it does |
| --- | --- |
| `proyectos` | Lists the registered projects with the first line of each card. |
| `donde_quedamos(proyecto)` | "Where we left off". Returns the card, the components that have a page, the last changes (who, what, why, where, what was tested), pending items, ideas (from recent sessions, plus the latest half-finished ones) and warnings, under a fixed size budget. Entries that were rebuilt from history are marked `(reconstruido)`. Verification is shown as a one-line count summary, followed by at most ten short detail lines per entry (test file names only, with their source); further checks are summarized with the entry's path. |
| `registrar_acta(...)` | Files a session record: `proyecto`, `modelo`, `carpeta`, `que_hice`, `por_que`, `verificacion`, `pendiente`, and optionally `archivos`, `ideas` and `sesion`. The record is secret-filtered and queued for the scribe. |
| `buscar(consulta, ...)` | Keyword search over session records, change entries, cards, ideas, decisions, component pages, conversations and documents. |
| `leer(id_o_ruta, nivel)` | Reads an entry as a summary, in full, or with its sources. Takes ids such as `C-…`, `A-…`, `I-…` (idea), `D-…` (decision), `COMP:<slug>:<component>`, `FICHA:<slug>`, `conv:<tool>:<session>#m<n>` and `doc:<path>`. |
| `historial_archivo(proyecto, ruta)` | The change history of one file of a project. |

### Main pieces

- **Library.** A folder of Markdown files with TOML headers, versioned with its own git repository (session
  records, change entries, cards, ideas, decisions, component pages and review markers; filtered copies of
  conversations and `proyecto.toml` live alongside them in the library folder). Each project has:
  - a `proyecto.toml`;
  - a card (`FICHA.md`) and review state (`revision.toml`);
  - its session records (`A-…`) and change entries (`C-…`);
  - its ideas (`I-…`), decisions (`D-…`) and component pages (`componentes/`);
  - filtered copies of its conversations.
- **Index.** A SQLite database with full-text search (FTS5). It also holds the scribe's job queue, read markers
  and daily token usage. The document/FTS5 index can be rebuilt from the library with `alejandria reindexar`.
- **Watcher.**
  - Reads Claude Code, Codex, OpenCode and Antigravity transcripts and assigns each one to a project by its
    working folder.
  - Extracts edits and test runs, keeping the exit code and the output tail.
  - Stores a secret-filtered copy of each conversation.
  - Re-reads project documents, honoring `.gitignore` in git locations.
- **Scribe.** Processes the queue with retries and backoff. It tells apart:
  - provider *availability* errors (rate limit, overload, network): it waits an hour, with no cap;
  - real failures: it surfaces them after six attempts.

  It enforces a daily token cap, and it defers a record whose conversation copy is not fresh yet.
- **Notary.** Deterministic validation of the scribe's output:
  - every statement carries a citation;
  - cited sources exist;
  - there are no fenced code blocks;
  - titles are short and single-line.

  A rejected answer gets one correction attempt with the reasons.
- **Secret filter.** Applied on the way in, to records, conversations and diffs:
  - it redacts API keys, tokens, passwords and private keys, with canary tests;
  - configured paths, such as `.env*`, keys and credential files, are never read at all.

## Design principles

- **Local and private.** One executable. The server listens only on `127.0.0.1`. Nothing leaves your machine
  except the scribe's model call, and that call only gets filtered material.
- **Read-only towards your projects.** Alejandría reads repositories and agent transcripts. It never writes to
  them.
- **Evidence over claims.**
  - A test run counts as *verified* only when the conversation shows the command and its result.
  - Otherwise it stays *declared, without evidence*.
  - Every statement in a change entry cites where it came from.
- **Immediate visibility.** A session record appears in `donde_quedamos` as soon as it is filed, even if the
  scribe is busy or its provider is down. When the change entry arrives, it replaces the record.
- **Additive.** It complements each repository's own documentation; it does not replace it.
- **Bounded cost.** The scribe uses a small model, a daily token cap, and one correction attempt per record.

## Preliminary results

The milestone 1 pilot ran on a real private project with several components (a web UI, a backend and native
helpers), on 2026-12-06. It is **a single trial, not a benchmark**.

**Setup**

- **Baseline:** a new Claude Code session (Claude Opus) got the developer's usual handoff, a 48 KB Markdown
  document written about seven weeks earlier.
- **Relay with Alejandría:**
  - Codex did a real task: extending the Latin-American Spanish localization of the web UI. It filed a session
    record.
  - The scribe turned the record into a cited change entry in **83 seconds**.
  - A new Claude Code session (Claude Opus) got only this prompt: *"Continue the last work in \<project> using
    Alejandría"*.

**Measurements**

| Measure | Baseline (handoff) | Relay with Alejandría |
| --- | --- | --- |
| Time until it said how it would continue | 101 s | 100 s |
| Tokens until that point | 872,819 in (mostly cache reads), 9,411 out | 1,418,101 in (mostly cache reads), 9,667 out |
| Found the right location (folder, branch, uncommitted state) | Yes, after cross-checking the stale handoff with the log and the code | Yes, directly from the change entry |
| Knew what was tested and what was pending | Rebuilt it; the handoff carried 8 open questions and an old state | Yes. It resumed exactly the pending item and ran the tests as a baseline (387 → 388 passing) |
| Asked the developer anything | Yes, one question at the end | No. It worked 33 minutes with 7 subagents and filed its own session record |
| Scribe cost | — | $0.0148 for the Codex record and $0.0141 for the Claude record, one attempt each |

**What this suggests**

- **The difference is not speed.** Time to decide was about the same.
- **The difference is the reconstruction.** The relayed session did not rebuild the state from stale notes and
  did not need to ask anything.
- **The loop closes.** It left its own record, so the next agent can continue the same way.
- **The cost is small.** It was about a cent and a half per record.

**Limitations.** Read the results with care:
- the two tasks were different;
- the baseline prompt asked not to change anything, so a closing question was expected;
- the relay used more input tokens, mostly cache reads;
- this is one run on one project.

Milestone 2 will measure on a larger history.

## How it was built

Alejandría was designed and directed by its author and implemented with AI coding agents, under a
spec-first process with independent review. Every step was reviewed before moving on.

1. **Design.** A written spec settled:
   - the problem and the goals;
   - what is out of scope and what would count as failure;
   - the architecture, the MCP interface, the milestones and the pilot's success criterion.
2. **Plan.** Milestone 1 was split into 11 tasks. Each one has exact interfaces, values and tests.
3. **Implementation.** Each task was implemented by a coding agent, mostly OpenAI Codex CLI, following
   test-driven development. A Claude Code session (Claude Opus) acted as orchestrator and auditor:
   - it wrote each task's brief;
   - it read every diff;
   - it ran the full suite;
   - it sent defects back.
4. **Review.**
   - **Per task:** an independent reviewer agent checked each task for spec compliance and code quality.
   - **Whole branch:** a final review of the whole branch found 7 important and 17 minor issues. They were
     fixed in follow-up rounds, and each round was re-reviewed.
   - **Live:** a check on the deployed server caught one more presentation defect.
5. **Pilot.** The pilot described above was run on a real project.

The result is one Rust binary with **530+ automated tests**: unit, integration and end-to-end, including
secret-filter canaries.

## Roadmap

**Milestone 1. Pilot: done.** A real handoff from another agent to Claude, on one project. It includes:
- the library with secret filtering on ingest;
- the five core MCP tools plus `proyectos`;
- the watcher with Claude Code and Codex readers;
- the scribe and the notary;
- a minimal project card;
- a basic web page.

**Milestone 2. Rebuilding a project's history: in progress.**
- Reconstruct a full project history from its documents and past conversations, starting with a cost estimate (**implemented**, with parallel scribe jobs, `--rehacer`, and live web progress/retry controls).
- Readers for **OpenCode** and **Antigravity** (**implemented**, under active hardening against live format updates).
- An explicit per-connection agent identifier (**implemented**: `?agente=...` query parameter or `X-Alejandria-Agente` header on `/mcp`, plus `claude_code` normalization).
- Anchoring each session record to its exact point in the conversation (**implemented**: timestamp windowing between consecutive session records).
- Guided CLI onboarding (`alejandria init`) and bilingual English/Spanish web UI & selectable scribe profiles (`EN | ES`, OpenAI/Anthropic/Gemini/Ollama) (**implemented**).
- Known issues from reviews: reader edge-cases, scale benchmarks on large histories, and remaining polish (**in progress**).

**Milestone 3. The rest: planned.**
- Semantic search, only if the measurements show that keyword search is not enough.
- The remaining web views (**implemented**: project overview, timeline, ideas board, decisions, conversations, components, search, `/escriba`).
- Optional hooks (**templates added** in [`hooks/`](hooks/README.md) for Claude Code, Codex, OpenCode, and `AGENTS.md`).
- Several projects (**supported** via `alejandria init --project <path>`).

**Later.** Optionally move the library to a private VPS.

## Getting started

> Alejandría is early software, developed and tested on **Windows 11** with stable Rust. Linux and macOS are
> untested.

### Requirements

- [Rust](https://www.rust-lang.org/tools/install), stable toolchain (edition 2024).
- `git` on the `PATH`.
- For the scribe (optional): a command-line model. The example configuration uses
  [Claude Code](https://docs.claude.com/en/docs/claude-code) in print mode with a small model.

> **Windows, GNU toolchain:** if the path of your Rust toolchain or of the checkout contains non-ASCII
> characters, the MinGW linker can fail. Use the default MSVC toolchain, or point Cargo at Rust's bundled
> `lld` in a local `.cargo/config.toml`:
>
> ```toml
> [target.x86_64-pc-windows-gnu]
> linker = "<rustup home>/toolchains/stable-x86_64-pc-windows-gnu/lib/rustlib/x86_64-pc-windows-gnu/bin/gcc-ld/ld.lld.exe"
> rustflags = ["-C", "linker-flavor=ld", "-C", "link-self-contained=yes"]
> ```

### Build and configure

```powershell
git clone https://github.com/Calandagan/Alejandria.git
cd Alejandria
cargo build --release
.\target\release\alejandria.exe init --project C:/code/my-project
```

`alejandria init` generates a valid `alejandria.toml` (defaulting to `idioma = "en"`), detects local Claude Code / Codex / OpenCode / Antigravity transcript folders read-only, and registers the project under `datos/biblioteca/<slug>/proyecto.toml` with Git branch and seed doc (`README.md`, `AGENTS.md`, etc.) auto-detection. Pass `--language es` for Spanish, or copy `alejandria.example.toml` manually if you prefer:

```toml
nombre = "My Project"
slug = "my-project"
componentes = ["web", "api"]
documentos_ficha = ["C:/code/my-project/README.md", "C:/code/my-project/AGENTS.md"]
exclusiones = [".claude/worktrees/**"]

[[ubicaciones]]
ruta = "C:/code/my-project"
tipo = "git"
rama_principal = "main"
```

Then build the project's card and start the server:

```powershell
.\target\release\alejandria.exe ficha my-project   # first card, uses the scribe
.\target\release\alejandria.exe servir             # MCP on http://127.0.0.1:8090/mcp, web UI on http://127.0.0.1:8090/
```

### Keep it running on Windows

On Windows, you can register a per-user scheduled task named `Alejandria` (no administrator rights needed).
It starts `scripts\servir-siempre.ps1` without a visible window at logon and again every 5 minutes as a
watchdog: if the server already answers 200 on the configured address, the watchdog does nothing; otherwise
it starts `scripts\iniciar.ps1`. The task runs only for the current user (interactive session, limited level)
and restarts on failure. Install it with:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\instalar-inicio.ps1
```

Remove it with (this deletes the task only; it does not stop a running server):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\quitar-inicio.ps1
```

### Other commands

| Command | What it does |
| --- | --- |
| `alejandria init [--idioma en\|es] [--proyecto <ruta>]` | Generates `alejandria.toml`, detects local agent transcript folders read-only, and optionally creates a project's `proyecto.toml` (English aliases `--language`, `--project`, `--name`, `--components`, `--branch`, `--force`). |
| `alejandria servir` | Starts the library, the HTTP server (MCP + web), the watcher and the scribe. |
| `alejandria estado` | Shows the scribe's active profile, queue, errors, jobs waiting for the provider, and today's usage. |
| `alejandria modelo [perfil]` | Lists the configured scribe model profiles or switches the active one. |
| `alejandria reintentar <id> [--proyecto <slug>]` / `--todos` | Reopens failed scribe jobs (optionally scoped to one project). `<id>` is a session record id, a reconstruction objective (`L0003`, `componente:api`) or a job number. |
| `alejandria ficha <slug>` | Regenerates a project's card. |
| `alejandria reindexar` | Rebuilds the index from the library. |
| `alejandria importar` | Copies every past conversation in the project locations (all Codex sessions, including compressed and archived ones), not only recent ones. |
| `alejandria reconstruir <slug> --estimar [--rehacer]` | Plans the reconstruction of a project's history and prints its estimated token cost (`--rehacer` clears a finished reconstruction while keeping reviewed ideas/decisions/card and live component updates). Nothing is sent to a model. |
| `alejandria reconstruir <slug> --aprobar <tokens>` | Approves the reconstruction with a token budget. |
| `alejandria reconstruir <slug>` | Prints the progress of an approved reconstruction. |

### Choosing the scribe model and language

- **Language (`idioma`):** `alejandria.example.toml` defaults to `idioma = "en"` so generated scribe entries, project cards, component pages, and the web UI start in **English** (set `idioma = "es"` if you prefer Spanish, and switch anytime with the `EN | ES` toggle in the web UI). Agents can also talk to Alejandría's MCP server in any language.
- **Model & provider profiles:** The default `[escriba]` configuration runs `claude` CLI (`haiku`), or you can define multiple profiles under `[escriba.perfiles.<id>]` mixing CLI commands (`tipo = "comando"`) and direct HTTP APIs (`tipo = "openai"` for OpenAI/Ollama/compatible servers, `tipo = "anthropic"`, `tipo = "gemini"`). Optional `precio_entrada_1m` / `precio_salida_1m` fields estimate daily USD cost for HTTP APIs. API keys are never stored in the config file: point `api_key_env` to an environment variable name instead (local OpenAI-compatible endpoints such as Ollama can omit `api_key_env`).
- **Hot switching, testing, and retries:** Visit **`/escriba`** in the web UI (or run **`alejandria modelo <perfil>`**) to switch profiles in hot, run a live **Test** check on any profile, and inspect or retry failed scribe jobs.

### Rebuilding a project's history

A project that existed before Alejandría has no session records. `reconstruir` rebuilds its history from what
is already there: the project's indexed documents, the copied conversations and the commits of every `git`
location. First, estimate the cost:

```powershell
.\target\release\alejandria.exe reconstruir my-project --estimar
```

```text
Fuentes: 412 (documentos 120, conversaciones 290, commits 2)
Lotes: 3
Caracteres: 410000
Tokens estimados: entrada 161399, salida 21905, total 183304
```

The estimate lists the sources (documents, conversations and commits), splits them into batches of up to
180,000 characters and assumes about 3.5 characters per token, plus a margin for retries. Each source is
measured as the text that will be sent, headers included, and each model call adds its fixed instructions
(and, when reading a batch, the project's component list). Documents are cut at 30,000 characters, and a
document that appears in several locations (a checkout and its worktrees, for example) counts once. The same goes for git history: a checkout and its worktrees share one history, which is
read once. Long conversations and long histories are split between messages or commits, never inside one. The
plan is saved in `datos/reconstruccion/<slug>/plan.json`. Estimating again replaces it, until it is approved
with `--aprobar <tokens>`.

An optional `[reconstruccion]` table in `proyecto.toml` tunes what goes in. Patterns are globs relative to each
location:

```toml
[reconstruccion]
investigacion = ["docs/research/**"]  # research notes: only their first 4,000 characters go in
excluir = ["docs/generated/**"]       # documents left out of the reconstruction
excluir_sesiones = ["<session id>"]   # conversations left out, by session id
zips = ["handoffs/**/*.zip"]          # the watcher also indexes the .md and .txt files inside these zips
```

Zips are read with Windows' own `tar.exe`, without extracting anything to disk. Their members go through the
same secret filter and exclusions as any other document.

### Running a reconstruction

The reconstruction runs as scribe jobs (by default one at a time, or in parallel with `trabajos_simultaneos`), so
**`alejandria servir` must be running** for it to make progress. The `reconstruir` commands only plan, approve
and report; they can run while the server is up.

1. Bring the library up to date. `alejandria importar` copies every past conversation of the project's
   locations, and `alejandria reindexar` rebuilds the index, documents and zip members included. A source that
   is not in the library or the index when you estimate is not in the plan.
2. Estimate: `alejandria reconstruir my-project --estimar`. You can estimate again as often as you like until
   you approve.
3. Approve: `alejandria reconstruir my-project --aprobar 6000000`. The number is the **total** budget of the
   reconstruction, counted from the first approval and including failed attempts. Approving again replaces
   the total; it does not add to it. To give 2M more tokens after spending 6M, approve `8000000`.
4. Leave `alejandria servir` running. The scribe reads every batch first, then assembles the project in
   phases: component pages, the card, the timeline month by month, and ideas and decisions. Session records
   and cards go ahead of reconstruction jobs in the queue.

**Parallel jobs.** By default the scribe processes one job at a time. `trabajos_simultaneos` in the
`[escriba]` table (default `1`) lets it process up to that many jobs at once: set it to 3 or 4 and a
reconstruction's reading batches and assembly objectives run in parallel and finish roughly that many times
sooner, producing the same library. Jobs that would write the same file or page (two jobs for the same
project card, the same component page or the same assembly group, for example) still never overlap. The
approved reconstruction budget and the daily token cap are checked before every provider call, so with
parallel jobs they can only be exceeded by what the calls already in flight spend.

To follow the progress, run `alejandria reconstruir my-project`, or `alejandria estado`, which also counts the
pending and failed jobs, shows today's usage and prints one progress line per reconstruction:

```text
Reconstrucción my-project: lectura 2/3 lotes, armado 0/0 objetivos, tokens 412000 de 6000000
```

The line counts the batches read (`lectura`), the assembly objectives done out of those queued so far
(`armado`; each phase's objectives are known when the phase starts) and the tokens used out of the budget.
When everything is done it says `Reconstrucción my-project: terminada`.

**If something fails:**

- A failed job retries on its own, after 1, 5, 15, 60 and 60 minutes. A response that fails validation (each
  attempt already includes one correction) is retried only once.
- A job whose model response still fails validation after its retry leaves its objective **omitted**: the plan
  moves on without it, and the progress line lists it, for example `omitidos: 1 lote (L0003). Para
  reintentarlos: alejandria reintentar <id>`. Retry it with `alejandria reintentar L0003`, or reopen every
  failed job with `alejandria reintentar --todos`. A retried assembly objective rebuilds its page. A retried
  batch only reaches the pages assembled after it is read, so retry omitted batches before the assembly is far
  along; once the plan has finished, a retried batch stores its facts but nothing assembles them.
- Any other error that repeats until the retries run out (the provider is down, the CLI session has expired, a
  timeout) is **not** omitted: it stops the plan, because skipping objectives for a cause that is not the
  model's response would empty the whole run. The progress line says so, for example `; detenida por 2
  trabajos en error: alejandria reintentar --todos`. Fix the cause, then run `alejandria reintentar --todos`:
  the stopped jobs go back to the queue and the plan carries on from there.
- When the budget runs out (the progress line shows the tokens used reaching the budget), the remaining jobs
  stop with the error `Se alcanzó el presupuesto aprobado de la reconstrucción.` They are not omitted: the
  plan waits. Approve a larger total with `--aprobar` and the stopped jobs start again.
- If the server stops halfway, start it again. Interrupted jobs go back to the queue, and at startup and every
  10 minutes the server queues whatever an approved plan is missing.

**Daily cap.** Reconstruction usage counts against `tope_tokens_diario` in the `[escriba]` table. When the
day's usage reaches the cap, the scribe takes no more jobs of any kind until midnight (local time), so session
records written in the meantime can wait until the next day. With a budget of 6M tokens and a cap of 2M, a
reconstruction takes at least three days.

**While a plan is not finished:**

- Don't change ideas in the web UI (their state or the reviewed mark). A reconstruction objective that is
  retried rewrites the ideas and decisions of its group: it overwrites those changes and removes the entries
  its new answer does not bring.
- Don't run `alejandria reindexar`: it empties the index and fills it again, and a batch read in the meantime
  skips the documents that are not back yet (`fuente no disponible`).
- Don't run `alejandria ficha`: the reconstruction writes the project's card in one of its phases, and one
  would overwrite the other.

### Connect your agents

Claude Code:

```powershell
claude mcp add --transport http --scope user alejandria http://127.0.0.1:8090/mcp
```

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.alejandria]
url = "http://127.0.0.1:8090/mcp"
```

Antigravity (`~/.gemini/config/mcp_config.json`):

```json
{ "mcpServers": { "alejandria": { "serverUrl": "http://127.0.0.1:8090/mcp" } } }
```

If an MCP client reports a generic client name, pass `?agente=<tool>` in the URL (for example `http://127.0.0.1:8090/mcp?agente=antigravity`) or send the `X-Alejandria-Agente` header.

Then tell your agents to use it (or copy the ready-to-use snippets and optional non-blocking Stop hook scripts in [`hooks/`](hooks/README.md)). Add a short block to the project's `AGENTS.md` / `CLAUDE.md`:

```markdown
This project is in Alejandría (project: `my-project`). At the start of a session, call `donde_quedamos`.
Before touching a file with history, call `historial_archivo`. At the end, call `registrar_acta`.
```

## A note on language

You can choose the output and web UI language: set `idioma = "en"` (the default in `alejandria.example.toml`) or `idioma = "es"` in `alejandria.toml`, or use the `EN | ES` toggle in the web UI. MCP tool descriptions are in English, while the stable tool identifiers, configuration keys, and Rust internals use Spanish terminology for backward compatibility. A short glossary:

| Spanish | English |
| --- | --- |
| acta | session record, filed by an agent |
| cambio | change entry, written by the scribe with citations |
| escriba | scribe, the LLM that writes change entries |
| notario | notary, the deterministic validator of the scribe's output |
| ficha | project card |
| vigilante | watcher |
| biblioteca | library |
| ubicación | location: a checkout, worktree or folder of a project |
| reconstrucción | rebuilding a project's history from its documents, conversations and commits |
| lote | batch of sources read together |
| donde_quedamos | "where we left off" |

## License

Alejandría is free software, released under the [GNU General Public License v3.0](LICENSE).
