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
  computeLineRange,
  createDiffSelection,
  formatHunkCommentPrompt,
  formatLineQuotePrompt,
  formatLineRef,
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
export {
  SEASONAL_MODES,
  createSeasonalController,
  resolveSeason,
  shouldAnimateSeasonal,
} from "./seasonal.js";
export {
  MAX_REF_CONVERSATIONS,
  buildGrillMePrompt,
  createSideChatController,
  mergeRefConversations,
  parseBoostSlash,
  parseDragRunPayload,
  serializeDragRunPayload,
} from "./side_chat.js";
export {
  buildDoctorSummary,
  cacheStatusLabel,
  createContextDoctorController,
  formatPermillePct,
} from "./context_doctor.js";
export {
  BUNDLE_MAX_BYTES,
  createBundlesController,
  validateBundleJsonClient,
} from "./bundles.js";
export {
  collectElicitationPayload,
  createElicitationController,
  extractElicitationFields,
} from "./elicitation.js";
export { chooseSpeechEngine } from "./sprache.js";
export {
  GLOSSAR,
  GLOSSAR_EN,
  GLOSSAR_KATEGORIEN,
  GLOSSAR_KATEGORIEN_EN,
  glossarFindeBegriff,
  glossarNormalisiere,
  glossarSuche,
} from "./glossary.js";
export {
  KV_ALTER,
  KV_MAX,
  kettenAbfrage,
  kettenGruppeName,
  kettenQuote,
  kettenSeit,
  kettenSumme,
  kettenWert,
} from "./chain_usage.js";
export {
  addDaysIso,
  applyMarkdownToolbar,
  buildAskPrompt,
  buildMapGraph,
  computeBacklinks,
  computeHealth,
  daysUntil,
  filterAndSortNotes,
  findWikilinkQuery,
  formatStaleBadge,
  noteHealthKind,
  renderKnowledgeMapSvg,
  todayIsoUtc,
} from "./knowledge_atlas.js";
