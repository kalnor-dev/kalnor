(function (root) {
  "use strict";

  const SUPPORTED = ["en", "de"];

  const CATALOGS = {
    en: {
      "status.title": "Connection status",
      "status.starting": "Starting Kalnor …",
      "status.connecting": "Connecting to Kalnor …",
      "status.connecting_short": "Connecting …",
      "status.connected": "Connected",
      "status.connected_port": "Connected ({port})",
      "status.disconnected": "Disconnected",
      "status.connect_service": "Connect Kalnor service",
      "status.unreachable": "Local Kalnor web service is not reachable.",
      "status.load_failed": "Could not load the workspace.",
      "action.reconnect": "Reconnect",
      "action.connect": "Connect",
      "action.open_in_browser": "Open in Browser",
      "action.back_to_workspace": "Back to workspace",
      "action.new_tab": "New tab",
      "action.close_tab": "Close tab",
      "action.back": "Back",
      "action.forward": "Forward",
      "action.reload": "Reload",
      "action.mute": "Mute",
      "action.unmute": "Unmute",
      "action.mute_title": "Mute tab",
      "action.downloads": "Downloads",
      "action.downloads_count": "Downloads ({count})",
      "action.downloads_title": "Open downloads folder",
      "action.stop": "Stop",
      "action.annotate_in_task": "Annotate in prompt",
      "action.attach_screenshot": "Attach screenshot to prompt",
      "tabs.aria": "Browser tabs",
      "tabs.default_title": "New Tab",
      "tabs.muted_badge": "(muted)",
      "nav.address_aria": "Address",
      "agent.controlling": "Agent is controlling browser …",
      "split.title": "Resize split view",
      "connect.title": "Connect to Kalnor",
      "connect.tunnel_before": "Open an SSH tunnel to the machine running Kalnor. Replace ",
      "connect.tunnel_after": " with your SSH host. Use the port of your web service on both sides.",
      "connect.login_before": "Generate a new login address on the Kalnor server with ",
      "connect.login_after": ". It is valid for two minutes.",
      "connect.url_label": "One-time login address",
      "connect.hint_invalid_url": "Enter the full login address from kalnor web login.",
      "connect.hint_opened_browser": "Login has been opened in your default browser.",
      "connect.hint_failed": "Login failed. Check the tunnel and generate a new login address.",
      "connect.hint_browser_new": "Generate a separate login address for your default browser.",
      "tray.open_desktop": "Open Desktop App",
      "tray.open_browser": "Open in Browser",
      "tray.quit": "Quit Desktop",
      "workspace.open_prompt_first": "Open a prompt field first.",
      "workspace.select_visible_text": "Select visible text in the browser on the right.",
      "workspace.annotation_prefix": "Browser note",
      "workspace.annotation_comment": "Comment",
      "workspace.capture_failed": "Could not capture the browser view.",
      "error.login_failed": "Login failed.",
      "error.no_session": "The service did not open a Kalnor session.",
      "error.workspace_open_failed": "Could not open the workspace. Check whether the local Kalnor web service is reachable.",
      "error.service_exited_on_start": "The local Kalnor web service exited during startup.",
      "error.startup_prefix": "Kalnor Desktop error"
    },
    de: {
      "status.title": "Verbindungsstatus",
      "status.starting": "Starte Kalnor …",
      "status.connecting": "Verbinde mit Kalnor …",
      "status.connecting_short": "Verbinde …",
      "status.connected": "Verbunden",
      "status.connected_port": "Verbunden ({port})",
      "status.disconnected": "Getrennt",
      "status.connect_service": "Kalnor-Dienst verbinden",
      "status.unreachable": "Der lokale Kalnor-Webdienst ist nicht erreichbar.",
      "status.load_failed": "Die Arbeitsfläche konnte nicht geladen werden.",
      "action.reconnect": "Neu verbinden",
      "action.connect": "Verbinden",
      "action.open_in_browser": "Im Browser öffnen",
      "action.back_to_workspace": "Zur Arbeitsfläche",
      "action.new_tab": "Neuer Tab",
      "action.close_tab": "Tab schließen",
      "action.back": "Zurück",
      "action.forward": "Vor",
      "action.reload": "Neu laden",
      "action.mute": "Stumm",
      "action.unmute": "Ton an",
      "action.mute_title": "Tab stummschalten",
      "action.downloads": "Downloads",
      "action.downloads_count": "Downloads ({count})",
      "action.downloads_title": "Download-Ordner öffnen",
      "action.stop": "Stop",
      "action.annotate_in_task": "Im Auftrag anmerken",
      "action.attach_screenshot": "Ausschnitt an Auftrag anhängen",
      "tabs.aria": "Browser-Tabs",
      "tabs.default_title": "Neuer Tab",
      "tabs.muted_badge": "(stumm)",
      "nav.address_aria": "Adresse",
      "agent.controlling": "Agent steuert Browser …",
      "split.title": "Teilung verschieben",
      "connect.title": "Mit Kalnor verbinden",
      "connect.tunnel_before": "Öffne einen SSH-Tunnel zu dem Rechner, auf dem Kalnor läuft. Ersetze ",
      "connect.tunnel_after": " durch deinen SSH-Zielnamen. Verwende auf beiden Seiten den Port deines Webdienstes.",
      "connect.login_before": "Erzeuge auf dem Kalnor-Server mit ",
      "connect.login_after": " eine neue Anmelde-Adresse. Sie ist zwei Minuten gültig.",
      "connect.url_label": "Einmalige Anmelde-Adresse",
      "connect.hint_invalid_url": "Gib die vollständige Anmelde-Adresse aus kalnor web login ein.",
      "connect.hint_opened_browser": "Die Anmeldung ist im Standardbrowser geöffnet.",
      "connect.hint_failed": "Anmeldung fehlgeschlagen. Prüfe den Tunnel und erzeuge eine neue Anmelde-Adresse.",
      "connect.hint_browser_new": "Erzeuge für deinen Standardbrowser eine eigene Anmelde-Adresse.",
      "tray.open_desktop": "Desktop-App öffnen",
      "tray.open_browser": "Im Browser öffnen",
      "tray.quit": "Desktop beenden",
      "workspace.open_prompt_first": "Öffne zuerst ein Auftragsfeld.",
      "workspace.select_visible_text": "Markiere sichtbaren Text im rechten Browser.",
      "workspace.annotation_prefix": "Browser-Anmerkung",
      "workspace.annotation_comment": "Kommentar",
      "workspace.capture_failed": "Die Browseransicht konnte nicht übernommen werden.",
      "error.login_failed": "Anmeldung fehlgeschlagen.",
      "error.no_session": "Der Dienst hat keine Kalnor-Sitzung eröffnet.",
      "error.workspace_open_failed": "Die Arbeitsfläche konnte nicht geöffnet werden. Prüfe, ob der lokale Kalnor-Webdienst erreichbar ist.",
      "error.service_exited_on_start": "Der lokale Kalnor-Webdienst wurde beim Start beendet.",
      "error.startup_prefix": "Kalnor Desktop Fehler"
    }
  };

  /** Normalizes any language tag to a supported code; defaults to English (`"en"`). */
  function normalizeLang(raw) {
    if (typeof raw !== "string") return "en";
    const lower = raw.trim().toLowerCase();
    if (lower === "de" || lower.startsWith("de-") || lower.startsWith("de_")) return "de";
    return "en";
  }

  /** Detects initial desktop shell language from `KALNOR_LANG`, defaulting to `"en"`. */
  function detectLang(env) {
    const src = env && typeof env === "object" ? env : {};
    return normalizeLang(src.KALNOR_LANG);
  }

  /** Translates `key` for `lang` with optional `{name}` placeholder substitution. */
  function t(lang, key, params) {
    const code = normalizeLang(lang);
    const dict = CATALOGS[code] || CATALOGS.en;
    let text = Object.hasOwn(dict, key)
      ? dict[key]
      : (Object.hasOwn(CATALOGS.en, key) ? CATALOGS.en[key] : key);
    if (params && typeof params === "object") {
      for (const [name, value] of Object.entries(params)) {
        text = text.split("{" + name + "}").join(String(value));
      }
    }
    return text;
  }

  const api = { SUPPORTED, CATALOGS, normalizeLang, detectLang, t };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  } else {
    root.KalnorDesktopI18n = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
