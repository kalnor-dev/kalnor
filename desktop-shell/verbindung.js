"use strict";

const { t } = require("./i18n");

/** Kalnor login addresses as emitted by `web login`. Manual input uses the exact
 * 32-byte token contract. The local CLI historically accepted alphanumeric fixtures. */
function parseLoginUrl(raw, manual = false) {
  if (typeof raw !== "string" || raw.length > 512) return null;
  const match = /^http:\/\/kalnor\.localhost:([1-9][0-9]{0,4})\/login\?token=([A-Za-z0-9]+)$/.exec(raw);
  if (!match || match[0] !== raw || Number(match[1]) > 65535) return null;
  if (manual && !/^[0-9a-f]{64}$/.test(match[2])) return null;
  return { url: raw, origin: `http://kalnor.localhost:${match[1]}`, port: Number(match[1]) };
}

/** Redeems a one-time URL in an in-memory Chromium session. Only the server's
 * 303 to its own root is followed. Neither the login URL nor a response body is
 * exposed to any renderer. The real workspace subsequently opens at `/`. */
async function redeemLogin(net, isolated, login, lang = "en") {
  await isolated.setProxy({ mode: "direct" });
  await new Promise((resolve, reject) => {
    const request = net.request({ url: login.url, session: isolated, useSessionCookies: true, redirect: "manual" });
    let redirected = false;
    const timer = setTimeout(fail, 8000);
    function fail() {
      clearTimeout(timer);
      reject(new Error(t(lang, "error.login_failed")));
      request.abort();
    }
    request.on("error", fail);
    request.on("redirect", (status, method, url) => {
      if (redirected || status !== 303 || method !== "GET" || url !== new URL("/", login.origin).href) return fail();
      redirected = true;
      request.followRedirect();
    });
    request.on("response", response => {
      if (response.statusCode !== 200 || !redirected) return fail();
      clearTimeout(timer);
      resolve();
      request.abort();
    });
    request.end();
  });
  const cookies = await isolated.cookies.get({ url: login.origin, name: `kalnor_session_${login.port}` });
  if (!cookies.some(cookie => cookie.httpOnly && cookie.hostOnly && cookie.path === "/" &&
      cookie.sameSite === "strict" && /^[0-9a-f]{64}$/.test(cookie.value))) {
    throw new Error(t(lang, "error.no_session"));
  }
}

/** loadURL also resolves for HTTP 401. Require the authenticated main-frame document. */
async function openWorkspaceRoot(contents, origin, lang = "en") {
  const root = new URL("/", origin).href;
  let authenticated = false;
  const verify = (_event, url, status) => { authenticated = url === root && status === 200; };
  contents.on("did-navigate", verify);
  const timer = setTimeout(() => contents.stop(), 10000);
  try {
    await contents.loadURL(root);
    if (!authenticated || contents.getURL() !== root) throw new Error(t(lang, "error.login_failed"));
  } finally {
    clearTimeout(timer);
    contents.off("did-navigate", verify);
  }
}

module.exports = { parseLoginUrl, redeemLogin, openWorkspaceRoot };
