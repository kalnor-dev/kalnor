// One-click Plugin & Connector Bundles manager in Settings -> Configuration.
// Strictly CSP-compliant: textContent only, DOM builder helpers only.

import { byId, clear, el, tr } from "./dom.js";

export const BUNDLE_MAX_BYTES = 64 * 1024;

export function validateBundleJsonClient(rawText) {
  if (typeof rawText !== "string" || !rawText.trim()) {
    throw new Error(tr("bundles.err_empty", "Bundle file is empty."));
  }
  if (new TextEncoder().encode(rawText).length > BUNDLE_MAX_BYTES) {
    throw new Error(tr("bundles.err_size", "Bundle manifest must not exceed 64 KiB."));
  }
  let parsed;
  try {
    parsed = JSON.parse(rawText);
  } catch {
    throw new Error(tr("bundles.err_json", "Bundle file is not valid JSON."));
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(tr("bundles.err_object", "Bundle manifest must be a JSON object."));
  }
  if (parsed.version !== 1 || typeof parsed.id !== "string" || typeof parsed.name !== "string") {
    throw new Error(tr("bundles.err_schema", "Bundle manifest requires version: 1, id, and name."));
  }
  return parsed;
}

export function createBundlesController({ api, post, notify, onChanged }) {
  let busy = false;

  async function runAction(fn, okMsg) {
    if (busy) {
      return;
    }
    busy = true;
    try {
      await fn();
      if (okMsg) {
        notify(okMsg);
      }
      await load();
      if (typeof onChanged === "function") {
        onChanged();
      }
    } catch (err) {
      notify((err && err.message) || tr("bundles.err_action", "Bundle operation failed."));
    } finally {
      busy = false;
    }
  }

  function render(data) {
    const host = byId("konfig-bundles");
    if (!host) {
      return;
    }
    clear(host);

    const head = el("div", "konfig-kopf");
    const titleWrap = el("div");
    titleWrap.appendChild(
      el("h3", "ein-gruppe-titel", tr("bundles.title", "Plugin & Connector Bundles"))
    );
    titleWrap.appendChild(
      el(
        "p",
        "ein-hilfe",
        tr(
          "bundles.subtitle",
          "One-click install bundles combining MCP server config, skills, rules, and secret/OAuth templates."
        )
      )
    );
    head.appendChild(titleWrap);
    host.appendChild(head);

    const bundles = data && Array.isArray(data.bundles) ? data.bundles : [];
    const grid = el("div", "bundles-grid");

    bundles.forEach((b) => {
      const card = el("article", "bundle-karte" + (b.installed ? " installiert" : ""));
      const top = el("div", "bundle-kopf");
      top.appendChild(el("strong", "bundle-name", b.name || b.id));
      const badgeText = b.installed
        ? b.enabled
          ? tr("bundles.badge_active", "Active")
          : tr("bundles.badge_disabled", "Paused")
        : tr("bundles.badge_available", "Available");
      top.appendChild(el("span", "meta-chip bundle-badge", badgeText));
      card.appendChild(top);

      card.appendChild(el("p", "ein-hilfe bundle-desc", b.description || ""));

      const metaParts = [];
      if (b.mcp_count > 0) {
        metaParts.push(tr("bundles.meta_mcps", "{count} MCP", { count: b.mcp_count }));
      }
      if (b.skill_count > 0) {
        metaParts.push(tr("bundles.meta_skills", "{count} skills", { count: b.skill_count }));
      }
      if (b.rule_count > 0) {
        metaParts.push(tr("bundles.meta_rules", "{count} rules", { count: b.rule_count }));
      }
      if (metaParts.length > 0) {
        card.appendChild(el("p", "bundle-meta mono", metaParts.join(" · ")));
      }

      // Secret & OAuth templates
      const secrets = Array.isArray(b.secrets) ? b.secrets : [];
      if (secrets.length > 0) {
        const secList = el("ul", "bundle-secrets");
        secrets.forEach((s) => {
          const li = el("li", "bundle-secret-zeile");
          const stateTxt = s.set
            ? tr("bundles.secret_set", "configured")
            : tr("bundles.secret_missing", "missing");
          li.appendChild(
            el("span", "mono bundle-secret-key", s.key + " (" + stateTxt + ")")
          );
          if (s.oauth && Array.isArray(s.oauth.scopes) && s.oauth.scopes.length > 0) {
            li.appendChild(
              el(
                "span",
                "bundle-oauth-info",
                tr("bundles.oauth_scopes", "OAuth scopes: {scopes}", {
                  scopes: s.oauth.scopes.join(", "),
                })
              )
            );
          }
          if (b.installed && !s.set) {
            const quickForm = el("div", "bundle-secret-eingabe");
            const inp = el("input", "eingabe");
            inp.type = "password";
            inp.autocomplete = "off";
            inp.placeholder = s.hint || s.label || s.key;
            inp.ariaLabel = s.label || s.key;
            const saveBtn = el("button", "knopf klein-knopf", tr("bundles.save_secret", "Save key"));
            saveBtn.type = "button";
            saveBtn.addEventListener("click", () => {
              const val = inp.value.trim();
              if (!val) {
                return;
              }
              runAction(
                () => post("/api/settings/secrets", { file: "mcp", name: s.key, value: val }),
                tr("bundles.secret_saved", "Saved secret {key} in secrets/mcp.env.", { key: s.key })
              );
            });
            quickForm.append(inp, saveBtn);
            li.appendChild(quickForm);
          }
          secList.appendChild(li);
        });
        card.appendChild(secList);
      }

      const actions = el("div", "bundle-aktionen");
      if (!b.installed) {
        const installBtn = el("button", "knopf primaer klein-knopf", tr("bundles.install", "1-Click Install"));
        installBtn.type = "button";
        installBtn.addEventListener("click", () =>
          runAction(
            () => post("/api/settings/bundles/install", { id: b.id }),
            tr("bundles.installed_msg", "Installed bundle \"{name}\".", { name: b.name || b.id })
          )
        );
        actions.appendChild(installBtn);
      } else {
        const toggleBtn = el(
          "button",
          "knopf klein-knopf",
          b.enabled ? tr("bundles.disable", "Disable") : tr("bundles.enable", "Enable")
        );
        toggleBtn.type = "button";
        toggleBtn.addEventListener("click", () =>
          runAction(
            () => post("/api/settings/bundles/toggle", { id: b.id, enabled: !b.enabled }),
            b.enabled
              ? tr("bundles.disabled_msg", "Disabled bundle \"{name}\".", { name: b.name || b.id })
              : tr("bundles.enabled_msg", "Enabled bundle \"{name}\".", { name: b.name || b.id })
          )
        );
        const removeBtn = el("button", "knopf ghost klein-knopf", tr("bundles.uninstall", "Uninstall"));
        removeBtn.type = "button";
        removeBtn.addEventListener("click", () =>
          runAction(
            () => post("/api/settings/bundles/uninstall", { id: b.id }),
            tr("bundles.uninstalled_msg", "Uninstalled bundle \"{name}\".", { name: b.name || b.id })
          )
        );
        actions.append(toggleBtn, removeBtn);
      }
      card.appendChild(actions);
      grid.appendChild(card);
    });

    host.appendChild(grid);

    // Custom JSON manifest import
    const importRow = el("div", "bundle-import-zeile");
    const fileInput = el("input", "eingabe");
    fileInput.id = "bundle-import-file";
    fileInput.type = "file";
    fileInput.accept = ".json,application/json";
    fileInput.ariaLabel = tr("bundles.import_file_aria", "Select custom bundle JSON manifest");
    const importBtn = el("button", "knopf klein-knopf", tr("bundles.import_btn", "Import bundle JSON"));
    importBtn.type = "button";
    importBtn.addEventListener("click", async () => {
      const file = fileInput.files && fileInput.files[0];
      if (!file) {
        notify(tr("bundles.err_pick_file", "Choose a bundle .json file first."));
        return;
      }
      try {
        const text = await file.text();
        const manifest = validateBundleJsonClient(text);
        await runAction(
          () => post("/api/settings/bundles/install", { manifest }),
          tr("bundles.imported_msg", "Imported and installed bundle \"{name}\".", {
            name: manifest.name || manifest.id,
          })
        );
        fileInput.value = "";
      } catch (err) {
        notify((err && err.message) || tr("bundles.err_json", "Bundle file is not valid JSON."));
      }
    });
    importRow.append(fileInput, importBtn);
    host.appendChild(importRow);
  }

  async function load() {
    try {
      const data = await api("/api/settings/bundles");
      render(data);
    } catch {
      // Ignore transient errors when settings panel is closed.
    }
  }

  return { load };
}
