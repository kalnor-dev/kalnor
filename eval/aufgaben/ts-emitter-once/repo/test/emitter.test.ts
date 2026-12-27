import { test } from "node:test";
import assert from "node:assert/strict";
import { Emitter } from "../src/emitter.ts";

test("on und emit", () => {
  const e = new Emitter();
  const got: number[] = [];
  e.on("x", (n: number) => got.push(n));
  e.emit("x", 1);
  assert.deepEqual(got, [1]);
});
