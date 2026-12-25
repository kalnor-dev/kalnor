// Zentrale Cockpit-Orchestrierung (UI-Strangler Phase 2 + 3).
// Verbindet Command-Palette, Partial-Apply-Diff, Plan-Gate, Edit/Fork, Inbox und Projekt-Kontext.

import { createBranchController } from "./branches.js";
import { createBundlesController } from "./bundles.js";
import { createContextDoctorController } from "./context_doctor.js";
import { createDiffSelectController } from "./diff_select.js";
import { createElicitationController } from "./elicitation.js";
import { createInboxController } from "./inbox.js";
import { createPaletteController } from "./palette.js";
import { createPlanGateController } from "./plan_gate.js";
import { createProjectContextController } from "./project_context.js";
import { createSeasonalController } from "./seasonal.js";
import { createSideChatController } from "./side_chat.js";

export function createCockpit(bridge) {
  const palette = createPaletteController(bridge);
  const diff = createDiffSelectController(bridge);
  const planGate = createPlanGateController(bridge);
  const branches = createBranchController(bridge);
  const inbox = createInboxController(bridge);
  const projectContext = createProjectContextController(bridge);
  const sideChat = createSideChatController(bridge);
  const contextDoctor = createContextDoctorController(bridge);
  const bundles = createBundlesController({
    api: bridge.api,
    post: bridge.post,
    notify: bridge.notify,
    onChanged: bridge.onBundlesChanged,
  });
  const elicitation = createElicitationController({
    post: bridge.post,
    onDecided: bridge.onElicitationDecided,
  });
  const seasonal = createSeasonalController({
    getMode: bridge.getSeasonalEffect,
    onHide: bridge.hideSeasonalEffect,
    t: bridge.t,
  });

  return {
    palette,
    diff,
    planGate,
    branches,
    inbox,
    projectContext,
    sideChat,
    contextDoctor,
    bundles,
    elicitation,
    seasonal,
    onDetailReset() {
      diff.reset();
      planGate.reset();
      branches.reset();
      sideChat.reset();
      contextDoctor.reset();
      elicitation.reset();
    },
  };
}
