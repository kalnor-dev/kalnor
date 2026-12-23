// Projekt-Kontext-Editor fuer #dlg-projekt:
// instructions, default_backend, default_model, default_access, default_mcp, pinned_notes.

import { byId, clear, el, tr } from "./dom.js";

const MAX_INSTRUCTIONS_BYTES = 16 * 1024;
const VALID_ACCESS = new Set(["none", "read", "write", "exec"]);

export function parseListInput(text) {
  if (typeof text !== "string") {
    return [];
  }
  const seen = new Set();
  const out = [];
  text
    .split(/[\r\n,]+/)
    .map((part) => part.trim())
    .filter(Boolean)
    .forEach((item) => {
      if (!seen.has(item)) {
        seen.add(item);
        out.push(item);
      }
    });
  return out;
}

export function formatListInput(list, separator) {
  if (!Array.isArray(list) || list.length === 0) {
    return "";
  }
  return list.join(separator || "\n");
}

export function isValidPinnedNotePath(path) {
  if (typeof path !== "string") {
    return false;
  }
  const clean = path.trim();
  if (!clean || clean.startsWith("/") || clean.startsWith("~") || clean.includes("\\") || clean.includes("\0")) {
    return false;
  }
  const segs = clean.split("/");
  return segs.every((s) => s.length > 0 && s !== "." && s !== ".." && !s.startsWith("."));
}

export function validateProjectContext(values) {
  const instructions = typeof values.instructions === "string" ? values.instructions.trim() : "";
  if (instructions) {
    const bytes = new TextEncoder().encode(instructions).length;
    if (bytes > MAX_INSTRUCTIONS_BYTES) {
      return tr("project_context.instructions_too_large", "Project instructions must not exceed 16 KiB.");
    }
  }
  const access = typeof values.default_access === "string" ? values.default_access.trim() : "";
  if (access && !VALID_ACCESS.has(access)) {
    return tr("project_context.invalid_access", "Invalid access level.");
  }
  const notes = parseListInput(values.pinned_notes_text);
  for (let i = 0; i < notes.length; i += 1) {
    if (!isValidPinnedNotePath(notes[i])) {
      return tr("project_context.invalid_note_path", "Invalid note path: \"{path}\" (relative paths without .. or leading / only).", {
        path: notes[i],
      });
    }
  }
  return "";
}

export function buildProjectContextFields(values) {
  const instructions = typeof values.instructions === "string" ? values.instructions.trim() : "";
  const defaultBackend = typeof values.default_backend === "string" ? values.default_backend.trim() : "";
  const defaultModel = typeof values.default_model === "string" ? values.default_model.trim() : "";
  const defaultAccess = typeof values.default_access === "string" ? values.default_access.trim() : "";
  return {
    instructions: instructions || null,
    default_backend: defaultBackend || null,
    default_model: defaultModel || null,
    default_access: defaultAccess || null,
    default_mcp: parseListInput(values.default_mcp_text),
    pinned_notes: parseListInput(values.pinned_notes_text),
  };
}

export function createProjectContextController(bridge) {
  const instructionsEl = byId("projekt-instruktionen");
  const backendEl = byId("projekt-backend");
  const modelEl = byId("projekt-modell");
  const accessEl = byId("projekt-zugriff");
  const mcpEl = byId("projekt-mcp");
  const notesEl = byId("projekt-notizen");

  function syncBackendOptions(selectedValue) {
    if (!backendEl) {
      return;
    }
    const backends = bridge.getBackends();
    clear(backendEl);
    const noneOpt = el("option", "", tr("project_context.default_global", "Default (global)"));
    noneOpt.value = "";
    backendEl.appendChild(noneOpt);
    const seen = new Set();
    backends.forEach((b) => {
      if (!b || !b.backend || seen.has(b.backend)) {
        return;
      }
      seen.add(b.backend);
      const opt = el("option", "", b.label || b.backend);
      opt.value = b.backend;
      backendEl.appendChild(opt);
    });
    if (selectedValue && !seen.has(selectedValue)) {
      const custom = el("option", "", selectedValue);
      custom.value = selectedValue;
      backendEl.appendChild(custom);
    }
    backendEl.value = selectedValue || "";
  }

  function populate(project) {
    const p = project || {};
    if (instructionsEl) {
      instructionsEl.value = typeof p.instructions === "string" ? p.instructions : "";
    }
    syncBackendOptions(typeof p.default_backend === "string" ? p.default_backend : "");
    if (modelEl) {
      modelEl.value = typeof p.default_model === "string" ? p.default_model : "";
    }
    if (accessEl) {
      accessEl.value = typeof p.default_access === "string" ? p.default_access : "";
    }
    if (mcpEl) {
      mcpEl.value = formatListInput(p.default_mcp, ", ");
    }
    if (notesEl) {
      notesEl.value = formatListInput(p.pinned_notes, "\n");
    }
  }

  function readAndValidate() {
    const raw = {
      instructions: instructionsEl ? instructionsEl.value : "",
      default_backend: backendEl ? backendEl.value : "",
      default_model: modelEl ? modelEl.value : "",
      default_access: accessEl ? accessEl.value : "",
      default_mcp_text: mcpEl ? mcpEl.value : "",
      pinned_notes_text: notesEl ? notesEl.value : "",
    };
    const error = validateProjectContext(raw);
    if (error) {
      return { error, fields: null };
    }
    return { error: "", fields: buildProjectContextFields(raw) };
  }

  return {
    populate,
    readAndValidate,
  };
}
