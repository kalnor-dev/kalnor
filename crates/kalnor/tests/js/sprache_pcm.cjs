/* Der echte AudioWorklet-Code läuft mit synthetischen Monosamples. */
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const code = fs.readFileSync(path.join(__dirname, "../../src/web/app/sprache-pcm.js"), "utf8");

function aufnahme(rate, frames) {
  let Typ;
  let ergebnis;
  let meldungen = 0;
  class Prozessor {
    port = { postMessage: (daten) => { ergebnis = daten; meldungen++; } };
  }
  vm.runInNewContext(code, {
    AudioWorkletProcessor: Prozessor, sampleRate: rate,
    registerProcessor: (name, ctor) => { assert.equal(name, "kalnor-sprache"); Typ = ctor; }
  });
  const w = new Typ();
  const block = new Float32Array(128).fill(-0.5);
  for (let i = 0; i < frames; i += block.length) {
    if (!w.process([[block.subarray(0, Math.min(128, frames - i))]])) break;
  }
  w.port.onmessage({ data: "stop" });
  w.port.onmessage({ data: "stop" });
  assert.equal(meldungen, 1);
  const samples = new Int16Array(ergebnis.pcm, 0, ergebnis.anzahl);
  if (samples.length) {
    assert.equal(samples[0], -16384);
    assert.equal(samples.at(-1), -16384);
  }
  return samples.length;
}

for (const rate of [8000, 16000, 44100, 48000, 96000]) {
  assert.equal(aufnahme(rate, rate), 16000);
}
for (const n of [0, 1, 959999, 960000, 960001]) {
  assert.equal(aufnahme(16000, n), Math.min(960000, n));
}
