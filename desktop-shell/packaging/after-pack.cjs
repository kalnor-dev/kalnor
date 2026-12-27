// Prüft den fertigen Desktop-Client vor der Installer-Erstellung. Linux-Querbauten
// für macOS erhalten hier ihre lokale Ad-hoc-Signatur ohne Zertifikat oder Zeitserver.
const fs = require("node:fs/promises");
const path = require("node:path");
const { createRequire } = require("node:module");
const { execFile } = require("node:child_process");
const { promisify } = require("node:util");
const { pathToFileURL } = require("node:url");
const { signer } = require("./mac-signer.cjs");
const { applyElectronFuses } = require("./fuses.cjs");
const ausfuehren = promisify(execFile);

module.exports = async function afterPack({ packager, appOutDir, electronPlatformName }) {
  const projekt = path.resolve(packager.projectDir);
  const manifest = JSON.parse(await fs.readFile(path.join(projekt, "package.json"), "utf8"));
  const app = path.join(appOutDir, manifest.build.productName + ".app");
  const mac = electronPlatformName === "darwin";
  const asarDatei = path.join(mac ? path.join(app, "Contents/Resources") : path.join(appOutDir, "resources"), "app.asar");
  const laden = createRequire(path.join(projekt, "package.json"));
  const asar = await import(pathToFileURL(laden.resolve("@electron/asar")).href);

  for (const datei of manifest.build.files) {
    if (path.basename(datei) !== datei) throw new Error("Dateiname im Desktop-Manifest erwartet");
    const inhalt = asar.extractFile(asarDatei, datei);
    if (datei === "package.json") {
      const gepackt = JSON.parse(inhalt.toString("utf8"));
      if (gepackt.main !== manifest.main || gepackt.version !== manifest.version) {
        throw new Error("Einstieg oder Version im ASAR weicht vom Manifest ab");
      }
    } else if (!inhalt.equals(await fs.readFile(path.join(projekt, datei)))) {
      throw new Error("Abweichende Desktop-Ressource im ASAR: " + datei);
    }
  }

  // Flip Electron security fuses BEFORE any code signing so signatures cover the flipped binary.
  await applyElectronFuses({
    projectDir: projekt,
    appOutDir,
    electronPlatformName,
    manifest,
    packager,
  });

  if (!mac || process.platform !== "linux") return;
  const werkzeug = await signer();
  const rechte = path.resolve(projekt, manifest.build.mac.entitlements);
  const args = ["--config-file", "/dev/null", "sign", "--timestamp-url", "none",
    "--code-signature-flags", "runtime", "--entitlements-xml-file", rechte];
  const frameworks = "Contents/Frameworks";
  const helfer = await fs.readdir(path.join(app, frameworks), { withFileTypes: true });
  for (const eintrag of helfer.filter((datei) => datei.isDirectory() && datei.name.endsWith(".app"))) {
    const scope = frameworks + "/" + eintrag.name + ":";
    args.push("--code-signature-flags", scope + "runtime", "--entitlements-xml-file", scope + rechte);
  }
  await ausfuehren(werkzeug, [...args, app]);
  console.log("Lokale Ad-hoc-Signatur im macOS-Bundle erstellt: " + app);
};
