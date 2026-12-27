// Linux-Werkzeug für lokale macOS-Bundles. Die Hashes stammen aus SHA256SUMS
// des offiziellen apple-codesign/0.29.0-Releases. Pro Paketierprozess wird
// ausschließlich das geprüfte rcodesign für die jeweilige Host-CPU ausgepackt.
const fs = require("node:fs/promises");
const { rmSync } = require("node:fs");
const path = require("node:path");
const os = require("node:os");
const { createHash } = require("node:crypto");
const { execFileSync } = require("node:child_process");

const version = "0.29.0";
const builds = {
  x64: ["x86_64", "dbe85cedd8ee4217b64e9a0e4c2aef92ab8bcaaa41f20bde99781ff02e600002"],
  arm64: ["aarch64", "4af92c87ddf52f5f2d1258a3b4e56c7dcb8f1b2468df744976c5f139e031961f"],
};
let laufend;

async function herunterladen() {
  const build = builds[process.arch];
  if (!build) throw new Error("Der macOS-Querbau benötigt einen x64- oder arm64-Linux-Host.");
  const name = `apple-codesign-${version}-${build[0]}-unknown-linux-musl`;
  const url = `https://github.com/indygreg/apple-platform-rs/releases/download/apple-codesign/${version}/${name}.tar.gz`;
  const res = await fetch(url, { signal: AbortSignal.timeout(90000) });
  if (!res.ok) throw new Error("Download von rcodesign fehlgeschlagen: HTTP " + res.status);
  const archiv = Buffer.from(await res.arrayBuffer());
  if (createHash("sha256").update(archiv).digest("hex") !== build[1]) {
    throw new Error("SHA-256-Prüfung für rcodesign fehlgeschlagen.");
  }
  const tmp = await fs.mkdtemp(path.join(os.tmpdir(), "kalnor-mac-sign-"));
  process.once("exit", () => rmSync(tmp, { recursive: true, force: true }));
  const gepackt = path.join(tmp, "werkzeug.tar.gz");
  await fs.writeFile(gepackt, archiv);
  execFileSync("tar", ["-xzf", gepackt, "-C", tmp, "--", name + "/rcodesign"]);
  return path.join(tmp, name, "rcodesign");
}

exports.signer = () => (laufend ??= herunterladen());
