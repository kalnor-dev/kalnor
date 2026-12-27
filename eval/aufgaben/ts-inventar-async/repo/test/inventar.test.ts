import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { leseInventar } from "../src/inventar.ts";

test("summiert", (t, done) => {
  const d = mkdtempSync(join(tmpdir(), "inv-"));
  const p = join(d, "a.json");
  writeFileSync(p, JSON.stringify([{ kategorie: "x", menge: 2, preis: 3 }]));
  leseInventar(p, (err, s) => {
    assert.equal(err, null);
    assert.deepEqual(s, { x: 6 });
    done();
  });
});
