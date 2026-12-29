# Kalnor – User Guide

This guide covers setup, configuration, and daily use of Kalnor for end users—for both the **Web/Desktop interface** and the **command line (`kalnor`)**.

---

## 1. Overview & Getting Started

Kalnor is a local workspace for AI-assisted work across projects, files, terminal, knowledge, and usage tracking. All data stays local on your machine; `kalnor web` binds to `127.0.0.1` (loopback) by default, while optional `--bind` / `--allow-host` serves plain HTTP intended for encrypted overlay networks such as Tailscale or SSH port-forwarding.

### Ways to Start
- **Desktop app (`desktop-shell`)**: Launches the dedicated desktop window with the embedded web workspace.
- **Web interface in your browser**:
  ```sh
  kalnor web          # starts the local server
  kalnor web open     # opens the UI in your browser (or --app)
  ```
- **Sign in**: On first use or after session expiry, run once in your terminal:
  ```sh
  kalnor web login
  ```
  Sessions stay valid for a sliding 14-day window (30 days maximum).
- **Interactive CLI chat**:
  ```sh
  kalnor              # or: kalnor chat --cwd /path/to/project
  ```

---

## 2. Required vs. Optional – What Needs Setup?

| Area | Required? | Purpose | Where to Configure |
|---|---|---|---|
| **At least one backend** | **Yes (Required)** | Executes prompts (subscription CLI, API key, or local server) | **Settings → Backends** or **Settings → Configuration → Keys & API credentials** |
| **Local servers** | No (Optional) | Use or manage Ollama, `llama.cpp`, or LM Studio | **Settings → Local Servers** / `local-servers.json` |
| **Knowledge folder & scopes** | No (Optional) | Search Markdown notes, attach with `@`, protection scopes (`public`/`work`/`private`) | **Settings → Configuration** / `sources.json` |
| **Profile folder** | No (Optional) | Separate Git repo for shared rules, skills, and `environment.json` | **Settings → Configuration** |
| **MCP servers, Skills & keys** | No (Optional) | External tools (`environment.json`), Skills (`SKILL.md`), and API/MCP credentials (`0600`) | **Settings → Configuration** |
| **Multi-machine sync (`usage_sync`)** | No (Optional) | Sync usage across multiple machines conflict-free and view combined totals | **Settings → Configuration** / `sources.json` |
| **Extended access** | No (Optional) | In-app Terminal, project-free Research Browser, Desktop automation (all **off** by default) | **Settings → Interface** |
| **Development standards** | No (Optional) | Global or per-project rules & UI profile | **Settings → Standards** / `standards.v1.json` |
| **Custom providers/router/prices** | No (Optional) | Additional OpenAI/Anthropic endpoints or custom routing rules | `~/.config/kalnor/` (`providers.v1.json`, `router.v1.json`, …) |

---

## 3. Backends & Secrets (`Settings → Backends`)

Kalnor supports three categories of backends:

1. **Subscription / CLI backends**
   - **Claude Code (`claude`)**: Uses your local Claude CLI sign-in.
   - **Codex (`codex`)**: Uses your local Codex CLI sign-in.
   - **Antigravity (`agy`)**: Uses the local `agy` CLI (including live quota probing).
2. **API providers** *(optional — only needed when using API keys instead of subscription CLIs)*
   - **DeepSeek (`deepseek`)**, **Kimi (`kimi`)**, **Anthropic API (`anthropic-api`)**, **OpenRouter (`openrouter`)**, plus custom providers defined in `providers.v1.json`.
3. **Local models (`local`)**
   - Ollama, `llama.cpp`, or LM Studio on loopback (`127.0.0.1` / `localhost`).

### Storing API Keys & Honest Security Boundaries
Never place secrets inside a project repository. Store them exclusively in your user configuration directory:
- **Directly in the app**: Open **Settings → Configuration → Keys & API credentials** to manage built-in API provider keys (`DEEPSEEK_API_KEY`, `KIMI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY`) and `GITHUB_TOKEN` for MCP tools. Use **Add custom key** to manually add, replace, or delete any additional API keys or MCP tokens.
- **Honest storage & isolation boundaries**:
  - Values are stored locally in `~/.config/kalnor/secrets/keys.env` (provider API keys) and `~/.config/kalnor/secrets/mcp.env` (MCP tokens) with **file permissions `0600`** (directory `0700`, readable only by your OS user account) — **not additionally encrypted**.
  - Saved values are **never shown in plaintext again** in the UI (only *Set* / *Not set* status).
  - Model **tool calls** run inside the Linux `bwrap` sandbox (`bubblewrap >= 0.9.0`; on Ubuntu 24.04+, AppArmor requires an unprivileged `userns` profile for `/usr/bin/bwrap` or `kernel.apparmor_restrict_unprivileged_userns=0`) with `secrets/*`, `~/.ssh`, and `~/.gnupg` hidden and provider API keys stripped. Direct API/local provider tool children always run without network, whereas CLI agent runs share host network by default unless strict outbound filtering (`--egress-proxy`) is enabled. By contrast, the opt-in **In-App Terminal** (**off by default**) opens a real unsandboxed user shell with full OS user-account permissions (provider API keys are not injected into its environment, but as your user account it can access user-owned files on disk).
  - Known secrets are **automatically redacted in ledger events, logs, and web/CLI UI output**. They are **not** stripped from user-authored prompts prior to model dispatch (avoid pasting raw secrets into prompts; private-scope notes under `private/` are automatically withheld from external backends).
  - Boundary: Other unsandboxed processes running under your same OS user account can still read `0600` files; protect your account accordingly (e.g. full-disk encryption).

### Verifying Setup
- **Web UI**: **Settings → Backends** → click *Check sign-in* / *Check key* / *Check connection*, or open *How to set it up* for copyable steps.
- **CLI**:
  ```sh
  kalnor settings
  kalnor settings help deepseek
  kalnor settings check claude
  ```

---

## 4. Local Servers & Hardware (`Settings → Local Servers`, `Hardware`, `History`)

- **Auto-discovery**: Kalnor detects running local OpenAI-compatible servers (Ollama, `llama.cpp`, LM Studio) on loopback. Click **Adopt** (or run `kalnor settings adopt`) to save them to `~/.config/kalnor/local-servers.json`.
- **Managed `llama.cpp` servers**: Under **Settings → Local Servers**, create, start, and stop managed servers with model, `--ctx`, `--gpu-layers`, `--flash-attn`, `--cache-type-k/v`, and idle auto-stop (`kalnor local add|start|stop|status`).
- **Hardware & optimization**: Under **Hardware** (`kalnor settings hardware`), inspect detected GPUs, VRAM budget, RAM, and free disk space. Click **Optimize** (`kalnor settings optimize --server NAME`) to compute tailored parameters and **Benchmark** (`kalnor local bench`) to measure throughput.
- **History & undo**: Every change to `local-servers.json` is backed up. Under **History** (`kalnor settings history` / `kalnor settings undo`), review and revert changes with a preview.

---

## 5. Knowledge Repo, Profile Folder, MCP Servers & Skills (`Settings → Configuration`)

Under **Settings → Configuration**, you can manage your entire local user setup directly in the UI without editing JSON files by hand:

1. **Knowledge Folder & Protection Scopes (`sources.json`, optional)**:
   - **Connect an existing folder**: Enter the path to an existing Markdown knowledge repository (with `public/`, `work/`, `private/`) and click **Connect / Save**.
   - **Start from scratch**: Click **Create new knowledge folder** to initialize a fresh knowledge structure (`INDEX.md`, `log.md`, `public/`, `work/`, `private/`) at the chosen path and connect it automatically.
   - **Protection scopes**:
     - `public`: freely shareable notes and references.
     - `work`: work and project notes.
     - `private`: personal information, accounts, and local infrastructure. **Privacy rule**: Notes under `private/` are automatically withheld from external API backends so private data never leaks.
2. **Optional Profile Folder**:
   - If you keep your `environment.json`, rules (`AGENTS.md`), or `skills/` in a separate private Git repository across machines, set its path under **Optional profile folder**. Leave it empty to use `~/.config/kalnor/` directly.
3. **MCP Servers (`environment.json`, optional)**:
   - Under **MCP servers**, inspect the active source (`environment.json`), add or **edit** servers, pause/enable them, or delete them directly.
   - **Transports**: Supports **`stdio`** (local command + arguments), **`http`** (Streamable HTTP), and **`sse`** (Server-Sent Events) with URL and optional Bearer auth key.
   - **`stdio` trust boundary**: User-configured `stdio` MCP servers run as **local host processes outside `bwrap`** (receiving a sanitized base environment plus explicitly linked `secrets/mcp.env` variables), so only trusted, version-pinned MCP packages and binaries should be enabled.
   - **Secret-safe Env/Key linking**: Environment variables (`VAR=KEY`) and sensitive auth headers are always stored as placeholders (`${KEY}`) and resolved at runtime from `~/.config/kalnor/secrets/mcp.env` (`0600`) — plaintext tokens are never written to `environment.json`. Missing keys show a clickable warning badge that jumps straight to **Keys & API credentials**.
   - **Neutral templates**: Load ready-to-use neutral templates (`filesystem`, `github`, `fetch`, `postgres`, `remote-http`, `remote-sse`) into the form with one click, adjust paths/URLs, and save. Write operations always require your explicit approval.
4. **Skills (`SKILL.md`, optional)**:
   - Under **Skills (SKILL.md)**, Kalnor lists all detected skills from your active skills folder (as well as read-only source folders such as `skills-extern/`).
   - **Create & edit**: Use **New skill** or **Edit** to author skills in either **Structured** mode (slug, display name, description, instructions) or **Raw Markdown (`SKILL.md`)** mode with YAML frontmatter.
   - **Import**: Use **Import SKILL.md** to upload an existing Markdown skill file (up to 256 KiB) directly into the active skills folder. If a slug already exists, Kalnor prevents accidental overwrites unless you explicitly enable **Overwrite existing**.
5. **Daily Usage**:
   - Type `@` in the composer to attach notes and `/` to pick commands or skills.
   - Browse, curate, and verify notes in the **Knowledge** tab.
   - CLI tools: `kalnor wissen index`, `kalnor wissen check`, `kalnor wissen search <query>`.

---

## 6. Multi-Machine Usage Sync (`usage_sync`, optional)

Without extra configuration, Kalnor runs purely locally and stores usage in `ledger.sqlite` and `extern-usage.sqlite`.

If you use Kalnor on **multiple machines** (e.g. dual-boot Linux + Windows, or desktop + laptop) and want **Costs & Usage** to show both per-machine numbers and combined totals, enable `usage_sync` directly under **Settings → Configuration → Knowledge Database & Sync** (enable sync, target path, `machine_id`, and optional `Git sync`) or add the optional `usage_sync` block to `~/.config/kalnor/sources.json`:

```json
{
  "version": 1,
  "sources": {
    "public": {
      "root": "/path/to/knowledge-repo/public",
      "read": true,
      "write": false
    },
    "work": {
      "root": "/path/to/knowledge-repo/work",
      "read": true,
      "write": true
    },
    "private": {
      "root": "/path/to/knowledge-repo/private",
      "read": true,
      "write": true
    }
  },
  "usage_sync": {
    "path": "/path/to/sync-folder",
    "machine_id": "host-linux",
    "git_sync": true
  }
}
```

### `usage_sync` Fields
- **`path`** *(required when `usage_sync` is present)*: Any target folder—for example a subfolder in your knowledge repo (`.../private/usage`), a dedicated Git repo, or a synced cloud folder. Kalnor writes one file per machine and month: `<path>/<machine_id>/<YYYY-MM>.jsonl`. This prevents **merge conflicts** across machines.
- **`machine_id`** *(optional)*: Identifier for this machine (allowed: `a-z`, `0-9`, `.`, `_`, `-`, max 64 chars). Defaults to the system hostname if omitted.
- **`git_sync`** *(optional, default `false`)*: When `true` and `path` is inside a Git repo, `kalnor usage sync` runs `git pull --rebase` before importing and commits/pushes updated monthly files for the current machine afterward.

### Commands for Sync & Legacy Data
- **Sync now**:
  ```sh
  kalnor usage sync
  ```
  Exports local usage (ledger + detected external CLI sessions) to `<path>/<machine_id>/<YYYY-MM>.jsonl` and imports all foreign `machine_id` directories into `extern-usage.sqlite`.
  Optional overrides: `--path <DIR>`, `--machine <NAME>`, `--no-git`.
- **Import an existing `ledger.sqlite`**:
  ```sh
  kalnor usage import-ledger /path/to/ledger.sqlite --machine legacy-host
  ```
  Aggregates requests from an existing `ledger.sqlite` (e.g. before a reset) into the persistent usage archive under the chosen machine ID.
- **Manage archive files**:
  ```sh
  kalnor usage archive                      # list imported machines
  kalnor usage import FILE.json             # import an archive file (format v2)
  kalnor usage forget MACHINE --yes         # remove a machine from the archive
  ```
- **In the UI**: Under **Costs & Usage**, the **By Machine** table appears automatically when machine data is available, and the **Archive** section lets you upload or remove archive files directly.

---

## 7. Interface, Display & Extended Access (`Settings → Interface`)

### Input & Display
- **Language**: Switch between `🇩🇪 Deutsch` and `🇬🇧 English` (saved in your browser profile).
- **Send with Ctrl+Enter**: Switch between `Enter` to send (`Shift+Enter` for newline) and the legacy layout.
- **Display currency**: `EUR` (default, converted via ECB reference rate refreshed at most every 12 hours, shown with `≈`) or `USD`. Internal storage always stays exact.
- **Theme & palettes**: `System`, `Light`, or `Dark`, with 4 light palettes (`Kalnor Werkbuch`, `GitHub Light`, `Solarized Light`, `Catppuccin Latte`) and 4 dark palettes (`Kalnor Slate`, `Monokai`, `Catppuccin Mocha`, `Dracula`).
- **Desktop notifications**: Alerts you on finished runs or pending approvals when the tab is in the background.

### Extended Access Features (all OFF by default)
1. **Allow Terminal in the app**: Adds a *Terminal* tab with a real shell in the workspace (runs as your user, without sandbox, max 4 concurrent terminals, no provider API keys). Enforced server-side: when off, the server rejects every terminal connection. Copy works with `Ctrl+Shift+C`, smart `Ctrl+C`/`Cmd+C` when text is selected (without selection `Ctrl+C` continues to send `SIGINT` to the shell), and `Ctrl+Insert`.
2. **Browser research without a project**: Lets project-free conversations use an isolated, empty browser for reading and navigation only (no logins, no form submissions, unavailable with attachments).
3. **Desktop automation**: Lets Kalnor control desktop apps (`--mcp desktop --desktop-session ...`). Choose between *Allow all except blocked* (blocklist) and *Block all except allowed* (allowlist). Password fields always remain blocked.

---

## 8. Development Standards & UI Profile (`Settings → Standards`)

- **Global standards**: Stored in `~/.config/kalnor/standards.v1.json` and editable under **Settings → Standards**. Each option includes an expandable explanation and a live preview of active rules.
- **Project overrides**: A `.kalnor/standards.json` file in a project folder selectively overrides global defaults.
- **UI profile generator**: Generates `.kalnor/ui-profile.json` for automated UI checks (`kalnor ui-check`).
- **CLI**: `kalnor standards show`, `kalnor standards help`, `kalnor standards check`.

---

## 9. Daily Workflow

- **Access levels per run**:
  - `None`: Text-only response without file access.
  - `Read`: Read and search files without making edits.
  - `Write`: Edits land safely in a **Working Copy** (or **Git worktree**). Only after clicking **Apply** (`kalnor apply`) do they enter your project folder; **Discard** (`kalnor discard`) reverts everything.
  - `Exec`: Also allows running commands inside the sandbox (`--allow-command-net` optional for `codex`).
- **Task chains (`Chain`)**: Multi-stage pipeline **Plan → Implement → Verify → Review**. In **Router** mode (`auto`), Kalnor chooses the best model per step based on task, budget, and quotas and escalates automatically on failure; **Fixed** mode uses your fixed assignments.
- **Queue & dockable layout**: While a run is active, queue follow-up prompts with **Enqueue** or interrupt immediately with **Send now**. Terminal and detail panes can also be dragged to the bottom dock zone.
- **Dictate a draft.** In the terminal, press F4 to start recording and F4 again to stop. Escape cancels. In the desktop app or browser use the microphone button next to the input. The transcript appears at the cursor and stays editable, including while a run is active. Each recording lasts up to 60 seconds. The speech model runs on the Linux host that serves the workspace.
- **Inspect tool calls.** In *Activity*, open the tool count to see the calls for the selected run in chronological order. Select a call to inspect its recorded input, output and status. Select the most recent call in the compact view to go straight to its details.
- **Attachments & results**: Attach images (PNG, JPEG, WebP, GIF up to 5 MiB) via paste or file picker; inspect, annotate, or export generated files as ZIP/Markdown in the *Results* tab (`kalnor files`, `kalnor export`).

### Privacy Badge, “Strict local” Lock & `Local → Online` Switch Protection
A color-coded **privacy badge** in the conversation header shows where your data goes:
- **`Strict local`** *(green, framed)*: Server-locked local conversation — any attempt to switch to an online backend is permanently rejected.
- **`Local`** *(green)*: Purely local conversation — every turn so far has stayed on your machine via local models.
- **`Local · previously online`** *(amber)*: Currently running locally again, but earlier turns in this conversation used an online backend.
- **`Online · Subscription`** *(blue)*: Runs via your subscription CLI (`claude`, `codex`, `agy`) — prompts are sent to that provider.
- **`Online · API`** *(amber)*: Runs via an external API (`deepseek`, `kimi`, `anthropic-api`, `openrouter`, custom providers).

**Server-side “Strict local” lock (optional)**:
- When starting a new local conversation, toggle the **Local only** chip in the composer (or check **Lock local only (Strict local)** in the *Set up conversation* dialog) to enable the server-side lock.
- Any existing **purely local** conversation can also be locked retroactively using the **Lock local only** button next to the privacy badge (with a confirmation dialog).
- **Enforcement**: Once locked as `local_only`, the UI disables all online backends and the server strictly rejects any follow-up, queued turn, or fork targeting a subscription or external API backend with HTTP `409` (`local_only_locked`) — even with `skip_context`. The lock cannot be undone for that conversation; start a new conversation if you need an online backend.

When switching an **unlocked, purely local conversation** to an online backend, Kalnor prompts you before sending with **3 options**:
1. **Cancel**: Nothing is sent; the conversation stays local.
2. **Send online without history**: Starts a fresh session on the online backend **without** forwarding the previous local history (`skip_context: true`).
3. **Send online with history**: Explicit approval — sends the previous conversation context bridge to the online backend.

### Compacting Conversations (`/compact`) & Context Bridge
For long conversations, click **Compact** in the conversation header or type `/compact [focus]` to create a compact checkpoint:
- Kalnor starts a fresh session, summarizes goals, decisions, modified files, and next steps, and renders the checkpoint as a **visual divider** (*"Context compacted · fresh session from here"*) with a **collapsible summary** (`<details>`).
- Any subsequent backend/model switch or further `/compact` automatically starts its context bridge from the **latest completed compact checkpoint** (summary + newer turns only) instead of re-sending older pre-compaction turns.

### Resolving Conflicts When Applying Working-Copy Changes
If files in your real project folder changed after the working copy was created, Kalnor never overwrites them silently. The **Apply changes?** dialog offers **3 safe choices**:
1. **Save to new Git branch** *(primary option in Git repos)*: Creates a unique branch `kalnor/apply-<id>` from `HEAD` inside an isolated temporary `git worktree`, applies all eligible changes (excluding blocked/ignored paths), commits cleanly, and removes the temporary worktree — **leaving your real project folder completely untouched**. Kalnor then displays the branch name and a copyable `git merge kalnor/apply-<id>` command.
2. **Apply conflict-free files only**: Selectively applies only non-conflicting files while leaving conflicting files safely in the working copy.
3. **Overwrite all**: Enabled only after ticking the explicit confirmation checkbox.

### Working Copy (Overlay) vs. Git Branch (Worktree) & Cleanup

Choose the mode **before starting** on the start screen via the **`Git-Branch (Worktree)` / `Arbeitskopie (Overlay)`** chip (shown when a project folder, a CLI backend `claude`/`codex`/`agy`, and `Write` or `Exec` access are selected). `Git-Branch (Worktree)` is the default; once started, the mode is fixed for that conversation.

| Aspect | Working Copy (Overlay) | Git Branch (Worktree) |
|---|---|---|
| **Location on disk** | `~/.local/state/kalnor/worktrees/<session_id>/` (legacy folder name `worktrees/`; stores **only changed/new files** under `oben/`, not a full repo copy) | `~/.local/state/kalnor/git-worktrees/<id>/baum/` + real Git branch `kalnor/<id>` |
| **During a run** | Your real project folder and active branch (e.g. `main`) stay untouched. | Your real project folder and active branch stay untouched. |
| **Apply / Merge** | **Apply** (`kalnor apply`) writes changes atomically into your project folder and **immediately deletes them from `oben/`** (for partial apply, only unselected files remain in `oben/`). The empty folder shell, `meta.json`, and the single latest undo backup (`rueckgaengig/vorher/`, max 64 MiB) stay around for **Undo** and follow-up turns in the same conversation. | **Merge branch** auto-commits dirty worktree changes if needed and merges via `--ff-only` or a regular merge into the target branch (on conflict it aborts cleanly and keeps the branch). After a successful merge, the worktree, `kalnor/<id>` branch, and `git-worktrees/<id>/` directory are **deleted immediately**. |
| **Discard** | **Discard** (`kalnor discard`) empties `oben/` and `arbeit/` immediately; the discarded state is kept once (until the next discard) for **Undo discard**. | **Discard branch** removes the worktree, `kalnor/<id>` branch, and `git-worktrees/<id>/` directory **immediately and completely**. |
| **Final removal from disk** | When the conversation is permanently deleted from the **Trash** (manually or automatically after `trash_days`), Kalnor deletes `worktrees/<session_id>/` including the undo backup — **only if it has 0 pending changes** (safety net: unapplied changes are intentionally kept so nothing is lost). | Already removed on merge or discard. |

> **Tip before building/installing:** Before running a local build or install in your terminal (e.g. `fish scripts/install.fish`), check the workspace bar at the top of the conversation for **`Arbeitskopie: n Änderungen`** (pending working-copy changes) or an active task branch, and click **Apply** / **Merge branch** first — otherwise your terminal builds the old state on disk.

---

## 10. Keyboard Shortcuts & Local Slash Commands

### Keyboard Shortcuts (Web UI)
| Key | Action |
|---|---|
| `N` | New conversation |
| `/` | Search |
| `,` | Open Settings |
| `?` | Open Help & Glossary |
| `↑` / `↓` | Select conversation in list |
| `Enter` | Open selected conversation (list) / Send prompt (input) |
| `Shift`+`Enter` | New line in input |
| `Esc` | Close dialog/view, go back |

### Local Slash Commands (never interrupt a running task)
Type `/` in the composer for autocomplete:
- `/compact [focus]` – Compact conversation into a fresh session with a summary checkpoint
- `/usage`, `/cost` – Show usage and costs
- `/status` – Run status and quotas
- `/diff` – Open working copy changes
- `/model`, `/mcp` – Open Settings / model selection
- `/terminal` – Open Terminal tab in workspace
- `/wissen` – Open Knowledge view
- `/glossar [term]` / `/erklaere [term]` – Open Help & Glossary
- `/clear` – Start a new conversation
- `/help` – Show local command summary

---

## 11. Costs, Usage & Quotas

- **Costs & Usage view**: Filter by period (`Today`, `Week`, `Month`, `All`), origin (`All`, `Kalnor`, `External`), and grouping (**By System**, **By Machine**, **By Month**, **Chains**).
- **Quotas**: The rings in the bottom-left corner (and `kalnor quota [--refresh]`) display remaining hourly/weekly quotas and API balances with color-coded thresholds (`>= 70%` warning, `>= 85%` critical) and exact reset countdowns.
- **Claude statusline**: `kalnor statusline` reads Claude Code statusline JSON from `stdin` and updates quota observations.

---

## 12. Backup, Isolation & Configuration Files

### Maintenance & Isolated Testing
- `kalnor backup` – Creates consistent backups of `ledger.sqlite` and `extern-usage.sqlite`.
- **Host write boundaries:** Kalnor never modifies `~/.ssh/config`, `~/.gitconfig`, `~/.claude/`, `~/.codex/`, or other host tool configurations. Its own state lives in `KALNOR_CONFIG` (`~/.config/kalnor`), `KALNOR_DATA` (`~/.local/state/kalnor`), and standard XDG runtime/cache folders (`$XDG_RUNTIME_DIR/kalnor`, `$XDG_CACHE_HOME/kalnor`), plus `~/Kalnor/Allgemein` only when starting a project-free conversation with default settings. Explicit Git-worktree runs (`--worktree`, task chains, or Git-Branch mode) create standard `.git/worktrees/*` metadata and `kalnor/*` branches in the chosen project repository.
- **Isolated test mode:** Point `KALNOR_CONFIG` and `KALNOR_DATA` at isolated directories under `~/.cache/kalnor-try` (`mkdir -p -m 0700 ~/.cache/kalnor-try/config ~/.cache/kalnor-try/data`) or run in a disposable container to evaluate Kalnor cleanly without touching your regular setup.

### Configuration Files Overview
Default configuration directory: `~/.config/kalnor/` (overridable via `KALNOR_CONFIG`).
Default data directory (databases, sessions, working copies, worktrees): `~/.local/state/kalnor/` or XDG data dir (overridable via `KALNOR_DATA`).

| File | Purpose |
|---|---|
| `secrets/keys.env` | Provider API keys (`0600`) |
| `secrets/mcp.env` | Credentials/tokens for MCP servers (`0600`) |
| `sources.json` | Knowledge repo paths, `run` defaults, and optional `usage_sync` |
| `local-servers.json` | Registered and managed local model servers |
| `standards.v1.json` | Global development standards (editable in Settings) |
| `providers.v1.json` | Additional/custom provider definitions |
| `chains.v1.json` | Default roles for task chains |
| `router.v1.json` | Rules for the automatic model router |
| `prices.v3.json` | Price table for cost & equivalent calculations |
| `sandbox.v1.json` | Sandbox rules and allowed/blocked paths |
| `confidentiality.json` | Confidentiality and scope protection rules |

---

## 13. Common Issues & Quick Fixes

- **"Session expired"**: Run `kalnor web login` in your terminal and reload the page.
- **"Key missing" for an API backend**: Add the key to `~/.config/kalnor/secrets/keys.env` and click *Check key* in **Settings → Backends**.
- **Quota reached**: Check remaining reset time under **Quotas** or switch to another backend within the same conversation.
- **Changes not applied / conflict**: In the **Apply changes?** dialog, resolve conflicts safely via **Save to new Git branch** (`git merge kalnor/apply-…`) or **Apply conflict-free files only** without losing local edits in your project folder.
- **Orphaned turn ("Unknown (orphaned)")**: If a run was interrupted unexpectedly (e.g. after a restart or process crash), click **Close orphaned turn & continue** directly in the conversation view (or run `kalnor resolve --reason "..." <RUN_ID> cancelled-by-operator` in the CLI). Your conversation history is preserved and the next follow-up continues automatically via the context bridge.


---

## 14. Installation, Version Compatibility & Clean Uninstallation

Your **knowledge repository** (e.g. `kalnor-wissen`) and any optional external **profile folder (`env_dir`)** are never touched during a reset or uninstallation.

- **Checking existing data & version compatibility on install (`kalnor setup`):**
  ```sh
  kalnor setup                  # inspects existing data & version/schema (keep or backup & start fresh)
  kalnor setup --check-only     # checks compatibility only (exit 3 = newer data/downgrade, exit 4 = unversioned)
  kalnor setup --keep           # keeps existing data and updates install-state.json
  kalnor setup --reset          # moves existing config/data to a backup folder (kalnor-backup-...) and starts fresh
  ```
- **Windows:** The NSIS installer automatically checks for existing data and its version (`version.txt`), asks whether to keep or back up and start fresh, and during uninstallation (*Settings → Apps → Kalnor → Uninstall*) warns on version mismatch before removing local data (`%APPDATA%\kalnor`, `%LOCALAPPDATA%\kalnor`, `%USERPROFILE%\.config\kalnor`).
- **Linux (Arch / Debian / local):**
  ```sh
  kalnor uninstall                # checks data version vs. uninstaller; interactive prompt
  kalnor uninstall --keep-config --yes
  kalnor uninstall --purge-all --yes
  ```
  On Arch/Debian, `fish scripts/uninstall.fish` cleans up user services/files and then removes the system package (`sudo pacman -Rns kalnor` or `sudo apt purge kalnor`).
- **macOS:** Move `/Applications/Kalnor.app` to Trash and optionally remove `~/.config/kalnor`, `~/Library/Application Support/Kalnor`, `~/Library/Application Support/kalnor`, and `~/Library/Caches/Kalnor` (or run `kalnor uninstall`).

---

## 15. Connectors, Side Modes, Context Doctor & Mobile PWA

- **Plugin & Connector Bundles** (*Settings → Configuration*): Install curated bundles (GitHub, Cloudflare, Spotify, PostgreSQL Read-Only, Local Filesystem) or import your own JSON manifest (up to 64 KiB). Bundles combine MCP server templates (`${KEY}` placeholder enforcement and atomic staging), skills, active runtime rules (`rules/*.md`), and `https://`-validated secret/OAuth templates.
- **MCP Elicitation:** When an MCP server requests structured input mid-tool-call, Kalnor pauses the tool-call timeout, surfaces an inline form card (`Accept` / `Decline` / `Cancel`), and lists the pending prompt under **Needs you**.
- **Diff Line Click-to-Quote:** Click a line, `Shift+Click` a range (including expanded rows), or double-click in the diff viewer to quote `path:L12-L18` or the code snippet directly into the composer.
- **Parallel `/btw` Side Chat & Drag & Drop Context:** Ask quick isolated side questions via `/btw` without blocking or cluttering the main conversation or Inbox. Drag another conversation from the sidebar into the composer to attach it (or its compact summary) as context (up to 5 conversations, `local_only` enforced).
- **`/rubber-duck` & `/grill-me` Modes:** Run `/rubber-duck` for an independent second-model review of the plan and secret-filtered working-copy diff; run `/grill-me <topic>` to lock down open design decisions in a concise Q&A interview before editing files.
- **Context & Cache Doctor:** Inspect per-run and per-conversation prompt cache hit rates from the ledger plus token shares for rules, skills, MCP tool schemas, and conversation history in the **Details** panel.
- **Mobile PWA over LAN / Tailscale:** Start with `kalnor web --bind <LAN-or-Tailscale-IP> --allow-host <host>` (public IPs are rejected; serves plain HTTP intended for encrypted overlays such as Tailscale or SSH port-forwarding; `/manifest.webmanifest` remains auth-protected), generate a one-time mobile login link, and use the consolidated mobile bottom bar (`Chats`, `Inbox`, `Changes`, `Status`).
- **Push-to-Talk Voice Input:** Click/hold the microphone button or press `Alt+Space` in the composer to dictate via local `whisper.cpp` (offline) or the browser Web Speech API fallback.
- **Seasonal Composer Overlay** (*Settings → Interface → Seasonal effect*): Optional strict-CSP `<canvas>` overlay above the composer (`Auto`, `Off`, `Winter`, `New Year's Eve`). Respects `prefers-reduced-motion` and pauses when tabs are hidden.
