/** Prüft den gebündelten Build-Einstieg ohne Paketinstallation oder Netzwerkzugriff. */
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmod, copyFile, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

test('Paketbau prüft Ziel, Version, neues Artefakt und dessen Prüfsumme', {
  skip: process.platform === 'win32' && 'Der synthetische Arch-Builder verwendet einen Unix-Starter.',
}, async t => {
  const repo = await mkdtemp(join(tmpdir(), 'paket test '));
  t.after(() => rm(repo, { recursive: true, force: true }));
  for (const ordner of ['scripts', 'desktop-shell', 'bin', 'target/arch']) {
    await mkdir(join(repo, ordner), { recursive: true });
  }
  const script = join(repo, 'scripts/package.mjs');
  await copyFile(new URL('./package.mjs', import.meta.url), script);
  const bauen = (...args) => spawnSync(process.execPath, [script, ...args], {
    cwd: repo, env: { ...process.env, PATH: join(repo, 'bin') }, encoding: 'utf8',
  });
  assert.equal(bauen('--help').status, 0);
  assert.equal(bauen('unbekannt').status, 2);
  await writeFile(join(repo, 'Cargo.toml'), '[workspace.package]\nversion = "1.2.3"\n');
  const manifest = join(repo, 'desktop-shell/package.json');
  await writeFile(manifest, '{"version":"1.0.0"}');
  assert.match(bauen('arch').stderr, /Versionen/);
  await writeFile(manifest, '{"version":"1.2.3"}');
  const ausgabe = join(repo, 'target/arch');
  await writeFile(join(ausgabe, 'alt.pkg.tar.zst'), 'alt');
  const fish = join(repo, 'bin/fish');
  await symlink(process.execPath, join(repo, 'bin/node'));
  await writeFile(fish, '#!/usr/bin/env node\n');
  await chmod(fish, 0o755);
  assert.match(bauen('arch').stderr, /Kein neues Paket/);
  await writeFile(fish, '#!/usr/bin/env node\nrequire("node:fs").writeFileSync("target/arch/neu.pkg.tar.zst", "Testpaket");\n');
  const lauf = bauen('arch');
  assert.equal(lauf.status, 0, lauf.stderr);
  const hash = createHash('sha256').update('Testpaket').digest('hex');
  assert.equal(await readFile(join(ausgabe, 'neu.pkg.tar.zst.sha256'), 'utf8'), `${hash}  neu.pkg.tar.zst\n`);
});
