#!/usr/bin/env node
/** Baut ein lokales Installationspaket aus dem aktuellen Checkout. */
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { readdir, readFile, stat, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const repo = fileURLToPath(new URL('../', import.meta.url));
const desktop = fileURLToPath(new URL('../desktop-shell/', import.meta.url));
const hilfe = 'Aufruf: node scripts/package.mjs arch|debian|windows|macos';
const ziele = {
  arch: ['arch', '.pkg.tar.zst'],
  debian: ['debian', '.deb'],
  windows: ['desktop-installers', '.exe'],
  macos: ['desktop-installers', process.platform === 'darwin' ? '.dmg' : '.zip'],
};

/** Unterscheidet neu gebaute Pakete von älteren Dateien im Ausgabeordner. */
async function paketstand(ordner, endung) {
  const dateien = new Map();
  let inhalt;
  try {
    inhalt = await readdir(ordner, { withFileTypes: true });
  } catch (fehler) {
    if (fehler.code === 'ENOENT') return dateien;
    throw fehler;
  }
  for (const eintrag of inhalt) {
    if (!eintrag.isFile() || !eintrag.name.endsWith(endung)) continue;
    const info = await stat(join(ordner, eintrag.name), { bigint: true });
    dateien.set(eintrag.name, info.ctimeNs);
  }
  return dateien;
}

function ausfuehren(programm, argumente, cwd) {
  const lauf = spawnSync(programm, argumente, { cwd, stdio: 'inherit' });
  if (lauf.error) console.error(lauf.error.message);
  if (lauf.status !== 0) process.exit(lauf.status ?? 1);
}

// Unter Windows installiert npm einen .cmd-Starter. Alle an cmd.exe
// übergebenen Argumente stammen ausschließlich aus der festen Zielauswahl.
function npm(argumente) {
  if (process.platform === 'win32') {
    ausfuehren('cmd.exe', ['/d', '/c', 'npm.cmd', ...argumente], desktop);
  } else {
    ausfuehren('npm', argumente, desktop);
  }
}

const [ziel, ...weitere] = process.argv.slice(2);
if (weitere.length || !Object.hasOwn(ziele, ziel)) {
  const nurHilfe = !weitere.length && ['-h', '--help'].includes(ziel);
  console[nurHilfe ? 'log' : 'error'](hilfe);
  process.exit(nurHilfe ? 0 : 2);
}
const [unterordner, endung] = ziele[ziel];
const manifest = await readFile(join(repo, 'Cargo.toml'), 'utf8');
const workspace = manifest.split(/^\[workspace\.package\]\s*$/m)[1]?.split(/^\[/m)[0];
const version = workspace?.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
const desktopVersion = JSON.parse(await readFile(join(desktop, 'package.json'), 'utf8')).version;
if (!version || version !== desktopVersion) {
  console.error('Die Versionen in Cargo.toml und desktop-shell/package.json müssen übereinstimmen.');
  process.exit(1);
}
const ordner = join(repo, 'target', unterordner);
const vorher = await paketstand(ordner, endung);
if (ziel === 'arch' || ziel === 'debian') {
  ausfuehren('fish', [`packaging/${ziel}/build.fish`], repo);
} else {
  npm(['ci', '--include=dev']);
  const macBau = process.platform === 'darwin' ? 'dist:mac' : 'dist:mac:zip';
  npm(['run', ziel === 'windows' ? 'dist:win' : macBau]);
}

const danach = await paketstand(ordner, endung);
const neu = [...danach.keys()].filter(name => vorher.get(name) !== danach.get(name));
if (!neu.length) {
  console.error(`Kein neues Paket mit Endung ${endung} in ${ordner} gefunden.`);
  process.exit(1);
}
for (const name of neu.sort()) {
  const paket = join(ordner, name);
  const hash = createHash('sha256');
  for await (const block of createReadStream(paket)) hash.update(block);
  await writeFile(`${paket}.sha256`, `${hash.digest('hex')}  ${name}\n`);
  console.log(paket);
}
