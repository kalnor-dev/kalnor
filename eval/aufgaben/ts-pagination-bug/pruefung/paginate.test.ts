import { test } from "node:test";
import assert from "node:assert/strict";
import { paginate } from "../src/paginate.ts";

const liste = Array.from({ length: 11 }, (_, i) => i + 1);

test("erste Seite", () => {
  const s = paginate(liste, 1, 10);
  assert.deepEqual(s.items, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
  assert.equal(s.seite, 1);
  assert.equal(s.seitenGesamt, 2);
  assert.equal(s.hatNaechste, true);
});

test("letzte Seite", () => {
  const s = paginate(liste, 2, 10);
  assert.deepEqual(s.items, [11]);
  assert.equal(s.hatNaechste, false);
});

test("genau voll", () => {
  const s = paginate(liste.slice(0, 10), 1, 10);
  assert.equal(s.seitenGesamt, 1);
  assert.equal(s.hatNaechste, false);
});

test("hinter dem Ende", () => {
  const s = paginate(liste, 3, 10);
  assert.deepEqual(s.items, []);
  assert.equal(s.hatNaechste, false);
});

test("leer", () => {
  const s = paginate([], 1, 10);
  assert.equal(s.seitenGesamt, 0);
  assert.deepEqual(s.items, []);
});
