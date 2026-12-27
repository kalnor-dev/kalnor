import { test } from "node:test";
import assert from "node:assert/strict";
import { Emitter } from "../src/emitter.ts";

test("emit liefert boolean", () => {
  const e = new Emitter();
  assert.equal(e.emit("x"), false);
  e.on("x", () => {});
  assert.equal(e.emit("x"), true);
});

test("once laeuft einmal", () => {
  const e = new Emitter();
  let n = 0;
  e.once("x", () => n++);
  e.emit("x");
  e.emit("x");
  assert.equal(n, 1);
  assert.equal(e.listenerCount("x"), 0);
});

test("once mit verschachteltem emit", () => {
  const e = new Emitter();
  let n = 0;
  e.once("x", () => {
    n++;
    e.emit("x");
  });
  e.emit("x");
  assert.equal(n, 1);
});

test("off entfernt nur die erste Registrierung", () => {
  const e = new Emitter();
  let n = 0;
  const f = () => n++;
  e.on("x", f);
  e.on("x", f);
  e.off("x", f);
  assert.equal(e.listenerCount("x"), 1);
  e.emit("x");
  assert.equal(n, 1);
  e.off("x", () => {});
  e.off("gibtsnicht", f);
});

test("off fuer once-Handler", () => {
  const e = new Emitter();
  let n = 0;
  const f = () => n++;
  e.once("x", f);
  e.off("x", f);
  e.emit("x");
  assert.equal(n, 0);
});

test("Abmelde-Funktion ist idempotent und gezielt", () => {
  const e = new Emitter();
  let a = 0;
  let b = 0;
  const off = e.on("x", () => a++);
  e.on("x", () => b++);
  off();
  off();
  e.emit("x");
  assert.equal(a, 0);
  assert.equal(b, 1);
  assert.equal(e.listenerCount("x"), 1);
});

test("Selbst-Abmeldung ueberspringt niemanden", () => {
  const e = new Emitter();
  const got: string[] = [];
  const off1 = e.on("x", () => {
    got.push("1");
    off1();
  });
  e.on("x", () => got.push("2"));
  e.on("x", () => got.push("3"));
  e.emit("x");
  assert.deepEqual(got, ["1", "2", "3"]);
  got.length = 0;
  e.emit("x");
  assert.deepEqual(got, ["2", "3"]);
});

test("waehrend emit hinzugefuegte Handler laufen erst spaeter", () => {
  const e = new Emitter();
  const got: string[] = [];
  e.on("x", () => {
    got.push("a");
    e.on("x", () => got.push("neu"));
  });
  e.emit("x");
  assert.deepEqual(got, ["a"]);
});

test("Fehler in Handler", () => {
  const e = new Emitter();
  const got: string[] = [];
  e.on("x", () => {
    throw new Error("eins");
  });
  e.on("x", () => got.push("zwei"));
  e.on("x", () => {
    throw new Error("drei");
  });
  assert.throws(() => e.emit("x"), /eins/);
  assert.deepEqual(got, ["zwei"]);
});

test("Argumente", () => {
  const e = new Emitter();
  let got: unknown[] = [];
  e.on("x", (...a: unknown[]) => (got = a));
  e.emit("x", 1, "b");
  assert.deepEqual(got, [1, "b"]);
});
