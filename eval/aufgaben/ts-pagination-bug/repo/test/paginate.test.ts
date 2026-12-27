import { test } from "node:test";
import assert from "node:assert/strict";
import { paginate } from "../src/paginate.ts";

test("leere Liste", () => {
  const s = paginate([], 1, 10);
  assert.deepEqual(s.items, []);
  assert.equal(s.hatNaechste, false);
});
