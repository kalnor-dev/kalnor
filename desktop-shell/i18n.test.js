"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { SUPPORTED, CATALOGS, normalizeLang, detectLang, t } = require("./i18n");

function placeholders(text) {
  return Array.from(text.matchAll(/\{([a-zA-Z0-9_]+)\}/g), (m) => m[1]).sort();
}

test("en and de desktop catalogs have identical keys, non-empty values, and matching placeholders", () => {
  assert.deepEqual(SUPPORTED, ["en", "de"]);
  const enKeys = Object.keys(CATALOGS.en).sort();
  const deKeys = Object.keys(CATALOGS.de).sort();
  assert.deepEqual(deKeys, enKeys);
  for (const key of enKeys) {
    assert.equal(typeof CATALOGS.en[key], "string", `en:${key}`);
    assert.equal(typeof CATALOGS.de[key], "string", `de:${key}`);
    assert.ok(CATALOGS.en[key].trim().length > 0, `empty en:${key}`);
    assert.ok(CATALOGS.de[key].trim().length > 0, `empty de:${key}`);
    assert.deepEqual(placeholders(CATALOGS.de[key]), placeholders(CATALOGS.en[key]), `placeholders:${key}`);
  }
});

test("language detection defaults to en and normalizes supported tags", () => {
  assert.equal(normalizeLang(undefined), "en");
  assert.equal(normalizeLang(""), "en");
  assert.equal(normalizeLang("fr-FR"), "en");
  assert.equal(normalizeLang("en-US"), "en");
  assert.equal(normalizeLang("de"), "de");
  assert.equal(normalizeLang("de-DE"), "de");
  assert.equal(normalizeLang("DE_at"), "de");
  assert.equal(detectLang({}), "en");
  assert.equal(detectLang({ KALNOR_LANG: "de-DE" }), "de");
  assert.equal(detectLang({ KALNOR_LANG: "es" }), "en");
  assert.equal(t("en", "status.connected_port", { port: 8741 }), "Connected (8741)");
  assert.equal(t("de", "status.connected_port", { port: 8741 }), "Verbunden (8741)");
});

test("all data-i18n attributes in chrome.html exist in both en and de catalogs", () => {
  const html = fs.readFileSync(path.join(__dirname, "chrome.html"), "utf8");
  const matches = html.matchAll(/data-i18n(?:-(?:title|aria-label|placeholder))?="([^"]+)"/g);
  const keys = Array.from(matches, (m) => m[1]);
  assert.ok(keys.length >= 20, "expected chrome.html to declare i18n keys");
  for (const key of keys) {
    assert.ok(Object.hasOwn(CATALOGS.en, key), `missing en key: ${key}`);
    assert.ok(Object.hasOwn(CATALOGS.de, key), `missing de key: ${key}`);
  }
});

test("sandboxed preload scripts only require electron", () => {
  for (const file of ["preload-workspace.js", "preload-chrome.js"]) {
    const src = fs.readFileSync(path.join(__dirname, file), "utf8");
    const matches = Array.from(src.matchAll(/\brequire\(\s*["']([^"']+)["']\s*\)/g), (m) => m[1]);
    for (const mod of matches) {
      assert.equal(mod, "electron", `${file} must not require non-electron module: ${mod}`);
    }
  }
});

test("preload-workspace.js stays in sync with workspace.* catalog entries", () => {
  const src = fs.readFileSync(path.join(__dirname, "preload-workspace.js"), "utf8");
  const workspaceKeys = Object.keys(CATALOGS.en).filter((k) => k.startsWith("workspace."));
  assert.ok(workspaceKeys.length > 0);
  for (const lang of SUPPORTED) {
    for (const key of workspaceKeys) {
      assert.ok(src.includes(JSON.stringify(CATALOGS[lang][key])), `preload-workspace.js missing ${lang}:${key}`);
    }
  }
});
