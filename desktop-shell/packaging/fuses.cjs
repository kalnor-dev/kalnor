"use strict";

// Configures and applies Electron security fuses during packaging (before signing).
const fs = require("node:fs/promises");
const path = require("node:path");
const { createRequire } = require("node:module");
const { pathToFileURL } = require("node:url");

/**
 * Resolves the target Electron executable or macOS `.app` bundle path inside `appOutDir`.
 *
 * @param {object} options
 * @param {string} options.appOutDir - Output directory produced by electron-builder.
 * @param {string} options.electronPlatformName - Target platform (`darwin`, `win32`, `linux`).
 * @param {object} options.manifest - Parsed `package.json` manifest.
 * @param {object} [options.packager] - electron-builder packager instance (optional).
 * @returns {string} Absolute path passed to `@electron/fuses` `flipFuses`.
 */
function resolveExecutablePath({ appOutDir, electronPlatformName, manifest, packager }) {
  const productName = manifest.build.productName;
  if (electronPlatformName === "darwin") {
    return path.join(appOutDir, `${productName}.app`);
  }
  if (electronPlatformName === "win32") {
    const exeName = packager?.appInfo?.productFilename || productName;
    return path.join(appOutDir, `${exeName}.exe`);
  }
  if (electronPlatformName === "linux") {
    const exeName = packager?.executableName || manifest.build.executableName || manifest.name;
    return path.join(appOutDir, exeName);
  }
  throw new Error(`Unsupported Electron platform for fuses: ${electronPlatformName}`);
}

/**
 * Builds the canonical Electron V1 fuse configuration for Kalnor desktop releases.
 *
 * Security invariants:
 * - Disables Node execution/inspection vectors (`RunAsNode`, `NODE_OPTIONS`, `--inspect`).
 * - Disables extra `file://` privileges (`GrantFileProtocolExtraPrivileges`).
 * - Enables cookie encryption and ASAR integrity/isolation enforcement.
 * - Leaves `resetAdHocDarwinSignature` disabled because `after-pack.cjs` signs macOS bundles
 *   on Linux cross-builds (and electron-builder signs native macOS builds after `afterPack`).
 *
 * @param {object} fusesModule - Loaded `@electron/fuses` module namespace.
 * @returns {object} Fuse configuration suitable for `flipFuses`.
 */
function buildFuseConfig(fusesModule) {
  const { FuseVersion, FuseV1Options } = fusesModule;
  return {
    version: FuseVersion.V1,
    resetAdHocDarwinSignature: false,
    [FuseV1Options.RunAsNode]: false,
    [FuseV1Options.EnableCookieEncryption]: true,
    [FuseV1Options.EnableNodeOptionsEnvironmentVariable]: false,
    [FuseV1Options.EnableNodeCliInspectArguments]: false,
    [FuseV1Options.EnableEmbeddedAsarIntegrityValidation]: true,
    [FuseV1Options.OnlyLoadAppFromAsar]: true,
    [FuseV1Options.GrantFileProtocolExtraPrivileges]: false,
  };
}

/**
 * Loads `@electron/fuses` from the project directory and flips fuses on the packaged target.
 * Fails closed if the resolved executable or `.app` bundle does not exist.
 *
 * @param {object} options
 * @param {string} options.projectDir - Desktop shell project root containing `package.json`.
 * @param {string} options.appOutDir - Output directory produced by electron-builder.
 * @param {string} options.electronPlatformName - Target platform (`darwin`, `win32`, `linux`).
 * @param {object} options.manifest - Parsed `package.json` manifest.
 * @param {object} [options.packager] - electron-builder packager instance (optional).
 * @param {object} [options.fusesModule] - Optional injected `@electron/fuses` module (for tests).
 * @returns {Promise<{ targetPath: string, fuseConfig: object }>} Applied target path and config.
 */
async function applyElectronFuses({
  projectDir,
  appOutDir,
  electronPlatformName,
  manifest,
  packager,
  fusesModule,
}) {
  const targetPath = resolveExecutablePath({
    appOutDir,
    electronPlatformName,
    manifest,
    packager,
  });

  // Fail closed when the expected packaged executable or bundle is missing.
  try {
    await fs.access(targetPath);
  } catch {
    throw new Error(`Electron target missing for fuse flipping: ${targetPath}`);
  }

  let mod = fusesModule;
  if (!mod) {
    const laden = createRequire(path.join(projectDir, "package.json"));
    mod = await import(pathToFileURL(laden.resolve("@electron/fuses")).href);
  }

  const fuseConfig = buildFuseConfig(mod);
  await mod.flipFuses(targetPath, fuseConfig);
  return { targetPath, fuseConfig };
}

module.exports = {
  resolveExecutablePath,
  buildFuseConfig,
  applyElectronFuses,
};
