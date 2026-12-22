// Zentrale Cockpit-Orchestrierung (UI-Strangler Phase 2 + 3).
// Verbindet Command-Palette, Partial-Apply-Diff, Plan-Gate, Edit/Fork, Inbox und Projekt-Kontext.

import { createBranchController } from "./branches.js";
import { createDiffSelectController } from "./diff_select.js";
import { createInboxController } from "./inbox.js";
import { createPaletteController } from "./palette.js";
import { createPlanGateController } from "./plan_gate.js";
import { createProjectContextController } from "./project_context.js";

export function createCockpit(bridge) {
  const palette = createPaletteController(bridge);
  const diff = createDiffSelectController(bridge);
  const planGate = createPlanGateController(bridge);
  const branches = createBranchController(bridge);
  const inbox = createInboxController(bridge);
  const projectContext = createProjectContextController(bridge);

  return {
    palette,
    diff,
    planGate,
    branches,
    inbox,
    projectContext,
    onDetailReset() {
      diff.reset();
      planGate.reset();
      branches.reset();
    },
  };
}
