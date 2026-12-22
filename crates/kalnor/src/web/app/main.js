// Einstiegspunkt der modularen Frontend-ES-Module (UI-Strangler Phase 2+3).
// Keine Inline-Skripte, DOM-Texte ausschliesslich ueber textContent unter strikter CSP.

export const UI_STRANGLER_PHASE = "2+3";

export { createCockpit } from "./cockpit.js";
export {
  buildPaletteItems,
  buildSearchUrl,
  filterPaletteCommands,
  nextPaletteIndex,
} from "./palette.js";
export {
  buildPartialApplyPayload,
  createDiffSelection,
  formatHunkCommentPrompt,
  formatSelectionLabel,
  getFileCheckState,
  isHunkSelected,
  registerFileHunks,
  summarizeSelection,
  toggleAllSelection,
  toggleFileSelection,
  toggleHunkSelection,
} from "./diff_select.js";
export { buildProceedPayload, isPlanGateActive } from "./plan_gate.js";
export { branchSwitcherForRun, buildForkPayload, groupBranchesByParent } from "./branches.js";
export { INBOX_GROUPS, groupInboxItems, inboxTargetTab } from "./inbox.js";
export {
  buildProjectContextFields,
  formatListInput,
  isValidPinnedNotePath,
  parseListInput,
  validateProjectContext,
} from "./project_context.js";
