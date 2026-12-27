import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fasseZusammen, leseInventar } from "../src/inventar.ts";

const d = mkdtempSync(join(tmpdir(), "inv-"));
const datei = (name: string, inhalt: string) => {
  const p = join(d, name);
  writeFileSync(p, inhalt);
  return p;
};
const a = datei("a.json", JSON.stringify([
  { kategorie: "obst", menge: 2, preis: 1.5 },
  { kategorie: "brot", menge: 1, preis: 3 },
  { kategorie: "obst", menge: 4, preis: 0.5 },
]));
const b = datei("b.json", JSON.stringify([{ kategorie: "brot", menge: 2, preis: 3 }, { kategorie: "milch", menge: 1, preis: 1 }]));

test("leseInventar liefert ein Promise", async () => {
  const r = leseInventar(a);
  assert.ok(r instanceof Promise);
  assert.deepEqual(await r, { obst: 5, brot: 3 });
});

test("Fehlermeldungen", async () => {
  const fehlt = join(d, "gibtsnicht.json");
  await assert.rejects(leseInventar(fehlt), { message: `Datei nicht lesbar: ${fehlt}` });
  const kaputt = datei("k.json", "{");
  await assert.rejects(leseInventar(kaputt), { message: `Ungueltiges JSON: ${kaputt}` });
  const objekt = datei("o.json", "{}");
  await assert.rejects(leseInventar(objekt), { message: "Inventar muss ein Array sein" });
});

test("fasseZusammen", async () => {
  assert.deepEqual(await fasseZusammen([a, b]), { obst: 5, brot: 9, milch: 1 });
  assert.deepEqual(await fasseZusammen([]), {});
});

test("fasseZusammen bricht beim ersten Fehler ab", async () => {
  const fehlt = join(d, "nix.json");
  const kaputt = datei("k2.json", "kaputt");
  await assert.rejects(fasseZusammen([a, fehlt, kaputt]), { message: `Datei nicht lesbar: ${fehlt}` });
});
