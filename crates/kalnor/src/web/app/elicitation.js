// MCP Elicitation mid-tool-call structured form card (#elc-inline).
// Strictly CSP-compliant: textContent only, DOM builder helpers only.

import { byId, clear, el, tr } from "./dom.js";

export function extractElicitationFields(schema) {
  if (!schema || typeof schema !== "object") {
    return [];
  }
  const props = schema.properties && typeof schema.properties === "object" ? schema.properties : {};
  const requiredSet = new Set(Array.isArray(schema.required) ? schema.required : []);
  return Object.keys(props).map((key) => {
    const spec = props[key] && typeof props[key] === "object" ? props[key] : {};
    const options = Array.isArray(spec.enum)
      ? spec.enum.filter((v) => typeof v === "string")
      : [];
    return {
      key,
      type: typeof spec.type === "string" ? spec.type : "string",
      title: typeof spec.title === "string" && spec.title.trim() ? spec.title.trim() : key,
      description: typeof spec.description === "string" ? spec.description.trim() : "",
      required: requiredSet.has(key),
      options,
      defaultValue: spec.default,
    };
  });
}

export function collectElicitationPayload(fields, rawValues) {
  const values = rawValues && typeof rawValues === "object" ? rawValues : {};
  const out = {};
  for (const field of Array.isArray(fields) ? fields : []) {
    const raw = values[field.key];
    if (field.type === "boolean") {
      out[field.key] = Boolean(raw);
      continue;
    }
    const text = raw === undefined || raw === null ? "" : String(raw).trim();
    if (!text) {
      if (field.required) {
        return {
          ok: false,
          error: tr("elicitation.required_missing", "Required field \"{field}\" is missing.", {
            field: field.title,
          }),
        };
      }
      continue;
    }
    if (field.type === "integer") {
      const n = Number.parseInt(text, 10);
      if (!Number.isFinite(n) || String(n) !== text) {
        return {
          ok: false,
          error: tr("elicitation.invalid_int", "Field \"{field}\" must be an integer.", {
            field: field.title,
          }),
        };
      }
      out[field.key] = n;
    } else if (field.type === "number") {
      const n = Number(text);
      if (!Number.isFinite(n)) {
        return {
          ok: false,
          error: tr("elicitation.invalid_num", "Field \"{field}\" must be a number.", {
            field: field.title,
          }),
        };
      }
      out[field.key] = n;
    } else {
      out[field.key] = text;
    }
  }
  return { ok: true, content: out };
}

export function createElicitationController({ post, onDecided }) {
  let activeKey = "";
  let busy = false;
  let currentSubmit = null;
  const decidedIds = new Set();

  const initAccept = byId("elc-inline-ja");
  const initDecline = byId("elc-inline-nein");
  const initCancel = byId("elc-inline-abbrechen");
  if (initAccept) initAccept.addEventListener("click", () => currentSubmit && currentSubmit("accept"));
  if (initDecline) initDecline.addEventListener("click", () => currentSubmit && currentSubmit("decline"));
  if (initCancel) initCancel.addEventListener("click", () => currentSubmit && currentSubmit("cancel"));

  function render(runId, items) {
    const card = byId("elc-inline");
    if (!card) {
      return;
    }
    const list = (Array.isArray(items) ? items : []).filter(
      (item) => item && item.elicitation_id && !decidedIds.has(item.elicitation_id)
    );
    const current = list[0] || null;
    if (!runId || !current || !current.elicitation_id) {
      activeKey = "";
      currentSubmit = null;
      card.hidden = true;
      return;
    }
    const key = runId + ":" + current.elicitation_id;
    card.hidden = false;
    if (key === activeKey) {
      return;
    }
    activeKey = key;

    const serverEl = byId("elc-inline-server");
    const msgEl = byId("elc-inline-msg");
    const fieldsHost = byId("elc-inline-fields");
    const errEl = byId("elc-inline-fehler");
    const acceptBtn = byId("elc-inline-ja");
    const declineBtn = byId("elc-inline-nein");
    const cancelBtn = byId("elc-inline-abbrechen");

    if (serverEl) serverEl.textContent = current.server || "mcp";
    if (msgEl) msgEl.textContent = current.message || tr("elicitation.default_msg", "Connector requests input");
    if (errEl) errEl.textContent = "";

    const fields = extractElicitationFields(current.requested_schema);
    const controls = new Map();

    if (fieldsHost) {
      clear(fieldsHost);
      fields.forEach((f) => {
        const wrap = el("label", "elc-feld");
        const lbl = el("span", "elc-feld-titel", f.title + (f.required ? " *" : ""));
        wrap.appendChild(lbl);
        if (f.description) {
          wrap.appendChild(el("span", "elc-feld-hilfe", f.description));
        }
        let input;
        if (f.type === "boolean") {
          input = el("input", "elc-check");
          input.type = "checkbox";
          input.checked = Boolean(f.defaultValue);
        } else if (f.options.length > 0) {
          input = el("select", "eingabe");
          if (!f.required) {
            const emptyOpt = el("option", "", "—");
            emptyOpt.value = "";
            input.appendChild(emptyOpt);
          }
          f.options.forEach((optVal) => {
            const opt = el("option", "", optVal);
            opt.value = optVal;
            input.appendChild(opt);
          });
          if (typeof f.defaultValue === "string") {
            input.value = f.defaultValue;
          }
        } else {
          input = el("input", "eingabe");
          input.type = f.type === "integer" || f.type === "number" ? "number" : "text";
          if (f.type === "number") {
            input.step = "any";
          } else if (f.type === "integer") {
            input.step = "1";
          }
          if (f.defaultValue !== undefined && f.defaultValue !== null) {
            input.value = String(f.defaultValue);
          }
        }
        controls.set(f.key, { field: f, input });
        wrap.appendChild(input);
        fieldsHost.appendChild(wrap);
      });
    }

    const submitDecision = async (action) => {
      if (busy) {
        return;
      }
      let payload = { action };
      if (action === "accept") {
        const rawValues = {};
        controls.forEach(({ field, input }, k) => {
          rawValues[k] = field.type === "boolean" ? input.checked : input.value;
        });
        const collected = collectElicitationPayload(fields, rawValues);
        if (!collected.ok) {
          if (errEl) errEl.textContent = collected.error;
          return;
        }
        payload = { action: "accept", content: collected.content };
      }
      busy = true;
      if (acceptBtn) acceptBtn.disabled = true;
      if (declineBtn) declineBtn.disabled = true;
      if (cancelBtn) cancelBtn.disabled = true;
      if (errEl) errEl.textContent = "";
      try {
        await post(
          "/api/runs/" +
            encodeURIComponent(runId) +
            "/elicitations/" +
            encodeURIComponent(current.elicitation_id),
          payload
        );
        decidedIds.add(current.elicitation_id);
        activeKey = "";
        card.hidden = true;
        if (typeof onDecided === "function") {
          onDecided(runId, current.elicitation_id);
        }
      } catch (err) {
        if (errEl) {
          errEl.textContent =
            (err && err.message) || tr("elicitation.submit_failed", "Could not submit elicitation response.");
        }
      } finally {
        busy = false;
        if (acceptBtn) acceptBtn.disabled = false;
        if (declineBtn) declineBtn.disabled = false;
        if (cancelBtn) cancelBtn.disabled = false;
      }
    };

    currentSubmit = submitDecision;
  }

  return {
    render,
    reset() {
      activeKey = "";
      currentSubmit = null;
      const card = byId("elc-inline");
      if (card) card.hidden = true;
    },
  };
}
