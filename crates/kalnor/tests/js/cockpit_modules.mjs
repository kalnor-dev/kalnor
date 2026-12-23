// Eigenstaendiger Node-ES-Modul-Test fuer alle UI-Strangler Phase 2+3 Cockpit-Module.
import assert from "node:assert/strict";
import "./sprache_pcm.cjs";

import {
  UI_STRANGLER_PHASE,
  buildPaletteItems,
  buildPartialApplyPayload,
  buildProceedPayload,
  buildProjectContextFields,
  buildSearchUrl,
  branchSwitcherForRun,
  buildForkPayload,
  createDiffSelection,
  filterPaletteCommands,
  formatHunkCommentPrompt,
  formatListInput,
  formatSelectionLabel,
  getFileCheckState,
  groupInboxItems,
  inboxTargetTab,
  isHunkSelected,
  isPlanGateActive,
  isValidPinnedNotePath,
  nextPaletteIndex,
  parseListInput,
  registerFileHunks,
  summarizeSelection,
  toggleAllSelection,
  toggleFileSelection,
  toggleHunkSelection,
  validateProjectContext,
} from "../../src/web/app/main.js";

assert.equal(UI_STRANGLER_PHASE, "2+3");

// ---------- 1. Command-Palette & FTS5-Suche ----------
assert.equal(buildSearchUrl("   "), "");
assert.equal(
  buildSearchUrl("auth token", { limit: 10, backend: "claude" }),
  "/api/search?q=auth+token&limit=10&backend=claude"
);
assert.equal(
  buildSearchUrl("<script>alert(1)</script>", { limit: 5 }),
  "/api/search?q=%3Cscript%3Ealert%281%29%3C%2Fscript%3E&limit=5"
);

const cmds = [
  { id: "c1", title: "Neuer Lauf", subtitle: "Starten", keywords: "neu auftrag" },
  { id: "c2", title: "Terminal öffnen", subtitle: "Shell", keywords: "konsole fish" },
];
assert.deepEqual(
  filterPaletteCommands(cmds, "fish shell").map((c) => c.id),
  ["c2"]
);
assert.equal(filterPaletteCommands(cmds, "").length, 2);

const paletteItems = buildPaletteItems({
  query: "auth",
  searchResults: [
    {
      run_id: "r_123",
      backend: "claude",
      model: "sonnet",
      cwd: "/repo",
      task_preview: "Auth Flow prüfen",
      snippet: "... Token-Refresh in auth.rs ...",
      matched_field: "assistant",
      updated_ts: new Date().toISOString(),
    },
    null,
  ],
  projects: [{ id: "p1", name: "AuthService", folder_display: "~/dev/auth", icon: "folder" }],
  commands: cmds,
});
assert.equal(paletteItems[0].kind, "run");
assert.equal(paletteItems[0].runId, "r_123");
assert.equal(paletteItems[0].badge, "Reply");
assert.equal(paletteItems[1].kind, "project");
assert.equal(paletteItems[1].projectId, "p1");

assert.equal(nextPaletteIndex(0, 3, "ArrowDown"), 1);
assert.equal(nextPaletteIndex(2, 3, "ArrowDown"), 0);
assert.equal(nextPaletteIndex(0, 3, "ArrowUp"), 2);
assert.equal(nextPaletteIndex(1, 3, "Home"), 0);
assert.equal(nextPaletteIndex(0, 3, "End"), 2);
assert.equal(nextPaletteIndex(0, 0, "ArrowDown"), -1);

// ---------- 2. Selektiver Diff-Viewer (Partial Apply) & Hunk-Kommentare ----------
const sel = createDiffSelection([
  { path: "src/a.rs", kind: "changed", conflict: false, blocked: null, ignored: false, hunk_count: 3 },
  { path: "src/b.rs", kind: "changed", conflict: true, blocked: null, ignored: false, hunk_count: 2 },
  { path: "target/out", kind: "new", conflict: false, blocked: null, ignored: true },
  { path: ".git/HEAD", kind: "changed", conflict: false, blocked: "geschützt", ignored: false },
]);
assert.equal(sel.eligible.size, 2);
assert.equal(summarizeSelection(sel).allSelected, true);
assert.deepEqual(summarizeSelection(sel).selectedConflicts, ["src/b.rs"]);

registerFileHunks(sel, "src/a.rs", [{ index: 0 }, { index: 1 }, { index: 2 }]);
toggleHunkSelection(sel, "src/a.rs", 1, false, [0, 1, 2]);
assert.deepEqual(getFileCheckState(sel, "src/a.rs"), { checked: false, indeterminate: true });
assert.equal(isHunkSelected(sel, "src/a.rs", 0), true);
assert.equal(isHunkSelected(sel, "src/a.rs", 1), false);
assert.equal(isHunkSelected(sel, "src/a.rs", 2), true);

const partialPayload = buildPartialApplyPayload("hash-42", sel, false);
assert.deepEqual(partialPayload, {
  state_hash: "hash-42",
  files: ["src/b.rs"],
  hunks: { "src/a.rs": [0, 2] },
});
assert.equal(formatSelectionLabel(summarizeSelection(sel)), "Selection (1 file, 2 hunks)");

// Wieder-Aktivieren des letzten fehlenden Hunks stuft auf volle Datei hoch (nie doppelt in files + hunks!)
toggleHunkSelection(sel, "src/a.rs", 1, true, [0, 1, 2]);
assert.deepEqual(getFileCheckState(sel, "src/a.rs"), { checked: true, indeterminate: false });
const fullAgain = buildPartialApplyPayload("hash-42", sel, true);
assert.deepEqual(fullAgain, {
  state_hash: "hash-42",
  force_conflicts: true,
  files: ["src/a.rs", "src/b.rs"],
});
assert.equal("hunks" in fullAgain, false);

toggleAllSelection(sel, false);
assert.equal(buildPartialApplyPayload("hash-42", sel, false), null);
toggleFileSelection(sel, "src/b.rs", true);
assert.deepEqual(buildPartialApplyPayload("hash-42", sel, false), {
  state_hash: "hash-42",
  files: ["src/b.rs"],
});

const hunkPrompt = formatHunkCommentPrompt("src/a.rs", {
  old_start: 10,
  new_start: 12,
  lines: [
    { kind: " ", text: "let x = 1;" },
    { kind: "-", text: "let y = 2;" },
    { kind: "+", text: "let y = 3;" },
  ],
});
assert.match(hunkPrompt, /Comment on `src\/a\.rs` \(@@ -10,2 \+12,2 @@\):/);
assert.match(hunkPrompt, /- let y = 2;/);
assert.match(hunkPrompt, /\+ let y = 3;/);

// ---------- 3. Interaktives Plan-Gate ----------
assert.equal(isPlanGateActive({ state: "waiting_plan_approval" }), true);
assert.equal(isPlanGateActive({ state: "running" }), false);
assert.equal(isPlanGateActive(null), false);
assert.deepEqual(buildProceedPayload("   "), {});
assert.deepEqual(buildProceedPayload("  Bitte ohne neue Abhängigkeit\0 "), {
  note: "Bitte ohne neue Abhängigkeit",
});

// ---------- 4. Edit & Fork + < 1/2 > Zweig-Umschalter ----------
const branches = [
  { parent_run_id: "r1", run_id: "r2a", index: 1, total: 3, title_preview: "Zweig A" },
  { parent_run_id: "r1", run_id: "r2b", index: 2, total: 3, title_preview: "Zweig B" },
  { parent_run_id: "r1", run_id: "r2c", index: 3, total: 3, title_preview: "Zweig C" },
];
assert.equal(branchSwitcherForRun("r1", branches), null);
const swMid = branchSwitcherForRun("r2b", branches);
assert.equal(swMid.current, 2);
assert.equal(swMid.total, 3);
assert.equal(swMid.prevRunId, "r2a");
assert.equal(swMid.nextRunId, "r2c");
const swFirst = branchSwitcherForRun("r2a", branches);
assert.equal(swFirst.prevRunId, null);
assert.equal(swFirst.nextRunId, "r2b");

assert.equal(buildForkPayload({ prompt: "   " }), null);
assert.deepEqual(buildForkPayload({ prompt: "Neuer Weg", fromHere: false }), { prompt: "Neuer Weg" });
assert.deepEqual(
  buildForkPayload({ prompt: "Ab hier", fromHere: true, overrides: { backend: "codex", model: "  " } }),
  { prompt: "Ab hier", from_here: true, backend: "codex" }
);

// ---------- 5. Unified Multi-Run-Inbox ----------
const grouped = groupInboxItems([
  { kind: "failed", run_id: "r4", title: "Kaputt", detail: "Exit 1" },
  { kind: "waiting_plan_approval", run_id: "r2", title: "Plan", detail: "Wartet" },
  { kind: "pending_apply", run_id: "r3", title: "Diff", detail: "2 Dateien" },
  { kind: "waiting_input", run_id: "r1", title: "MCP", detail: "Freigabe nötig" },
  { kind: "unknown_kind", run_id: "rx", title: "Ignoriert" },
]);
assert.deepEqual(
  grouped.map((g) => g.label),
  ["Approval", "Review plan", "Pending changes", "Errors"]
);
assert.equal(grouped[0].items[0].run_id, "r1");
assert.equal(inboxTargetTab("pending_apply"), "aenderungen");
assert.equal(inboxTargetTab("waiting_plan_approval"), "verlauf");

// ---------- 6. Projekt-Kontext-Editor ----------
assert.deepEqual(parseListInput("git, github\nplaywright, git"), ["git", "github", "playwright"]);
assert.equal(formatListInput(["a", "b"], ", "), "a, b");
assert.equal(isValidPinnedNotePath("work/wissen/arch.md"), true);
for (const bad of ["../secret.md", "/etc/passwd", "~/x.md", "work/.env", "work\\sub.md", "work//a.md", "a\0b.md"]) {
  assert.equal(isValidPinnedNotePath(bad), false, "muss ablehnen: " + bad);
}

const okBytes = "ä".repeat(8192); // 16384 UTF-8 Bytes (genau am Limit)
assert.equal(validateProjectContext({ instructions: okBytes, default_access: "write", pinned_notes_text: "" }), "");
const tooBig = "ä".repeat(8192) + "a"; // 16385 UTF-8 Bytes (ueber dem Limit)
assert.match(validateProjectContext({ instructions: tooBig, default_access: "", pinned_notes_text: "" }), /16 KiB/);
assert.match(validateProjectContext({ instructions: "", default_access: "root", pinned_notes_text: "" }), /access level/i);
assert.match(
  validateProjectContext({ instructions: "", default_access: "", pinned_notes_text: "../evil.md" }),
  /note path/i
);

assert.deepEqual(
  buildProjectContextFields({
    instructions: "  Immer Rust nutzen  ",
    default_backend: "",
    default_model: "  ",
    default_access: "write",
    default_mcp_text: "git, playwright",
    pinned_notes_text: "work/wissen/arch.md\npublic/kontext/index.md",
  }),
  {
    instructions: "Immer Rust nutzen",
    default_backend: null,
    default_model: null,
    default_access: "write",
    default_mcp: ["git", "playwright"],
    pinned_notes: ["work/wissen/arch.md", "public/kontext/index.md"],
  }
);

// ---------- 7. i18n-Aufloesung ueber KalnorI18n ----------
const prevWindow = globalThis.window;
try {
  globalThis.window = {
    KalnorI18n: {
      t(key, params) {
        const de = {
          "diff.one_file": "1 Datei",
          "diff.many_hunks": "{count} Hunks",
          "diff.selection_label": "Auswahl ({parts})",
          "inbox.group.waiting_input": "Freigabe",
        };
        let text = Object.hasOwn(de, key) ? de[key] : key;
        if (params) {
          for (const [k, v] of Object.entries(params)) {
            text = text.split("{" + k + "}").join(String(v));
          }
        }
        return text;
      },
    },
  };
  assert.equal(formatSelectionLabel(summarizeSelection({
    eligible: new Set(["a.rs", "b.rs"]),
    selectedFiles: new Set(["a.rs"]),
    selectedHunks: new Map([["b.rs", new Set([0, 2])]]),
    conflictPaths: new Set(),
  })), "Auswahl (1 Datei, 2 Hunks)");
  assert.equal(groupInboxItems([{ kind: "waiting_input", run_id: "r1" }])[0].label, "Freigabe");
} finally {
  if (prevWindow === undefined) delete globalThis.window;
  else globalThis.window = prevWindow;
}

console.log("cockpit_modules.mjs: alle Assertions bestanden");
