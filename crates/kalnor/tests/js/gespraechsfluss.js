// Ausfuehrbarer Test der Folge-Logik (Abschnittshinweis, effektives Backend/Modell/Effort)
// und Einreihen-Belegung (app.js, Abschnitte „Folge: Logik“ und „Sendetaste: Logik“ + EINREIHEN_MOEGLICH).
const assert = require("assert");

const BACKENDS = [
  {
    backend: "claude",
    startable: true,
    models: [
      { id: "claude-haiku-5-5", name: "Haiku 5.5", default: true },
      { id: "claude-opus-5-5", name: "Opus 5.5", default: false }
    ]
  },
  {
    backend: "codex",
    startable: true,
    models: [{ id: "gpt-5.4", name: "GPT 5.4", default: true }]
  },
  {
    backend: "agy",
    startable: true,
    models: []
  },
  {
    backend: "deepseek",
    startable: true,
    models: [
      { id: "deepseek-chat", name: "DeepSeek Chat", default: true },
      { id: "deepseek-reasoner", name: "DeepSeek Reasoner", default: false }
    ]
  },
  {
    backend: "local",
    startable: true,
    models: [
      { id: "ollama:qwen3:8b", name: "ollama:qwen3:8b", server: "ollama", server_kind: "ollama", default: true },
      { id: "llama:mistral", name: "llama:mistral", server: "llama", server_kind: "llamacpp", default: false }
    ]
  }
];

// ---------- CLI-Erkennung und Abschnittsregel ----------
assert.strictEqual(istCliBackend("claude"), true);
assert.strictEqual(istCliBackend("codex"), true);
assert.strictEqual(istCliBackend("agy"), true);
assert.strictEqual(istCliBackend("deepseek"), false);
assert.strictEqual(istCliBackend("kimi"), false);
assert.strictEqual(istCliBackend("local"), false);

assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("claude", "claude", "claude-opus-5-5", "claude-haiku-5-5"),
  false,
  "reiner Modellwechsel innerhalb claude braucht keinen neuen Abschnitt"
);
assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("codex", "codex", "gpt-5.4", "gpt-5"),
  false,
  "reiner Modellwechsel innerhalb codex braucht keinen neuen Abschnitt"
);
assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("agy", "agy", "m2", "m1"),
  false,
  "reiner Modellwechsel innerhalb agy braucht keinen neuen Abschnitt"
);
assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("codex", "claude", "gpt-5.4", "claude-haiku-5-5"),
  true,
  "Backendwechsel braucht immer einen neuen Abschnitt"
);
assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("deepseek", "deepseek", "deepseek-chat", "deepseek-chat"),
  false,
  "gleiches Provider-Modell braucht keinen neuen Abschnitt"
);
assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("deepseek", "deepseek", "deepseek-reasoner", "deepseek-chat"),
  true,
  "Modellwechsel beim Provider braucht einen neuen Abschnitt"
);
assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("deepseek", "deepseek", "deepseek-chat", ""),
  true,
  "Provider ohne vorheriges Modell braucht einen neuen Abschnitt"
);
assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("local", "local", "ollama:qwen3:8b", "ollama:qwen3:8b"),
  false,
  "gleiches lokales Modell braucht keinen neuen Abschnitt"
);
assert.strictEqual(
  folgeBrauchtNeuenAbschnitt("local", "local", "llama:mistral", "ollama:qwen3:8b"),
  true,
  "Modellwechsel bei local braucht einen neuen Abschnitt"
);

// ---------- folgeEffektivLogik ----------
const basisClaude = { backend: "claude", model: "claude-haiku-5-5", effort: "high" };
const effInitial = folgeEffektivLogik(basisClaude, {}, BACKENDS);
assert.strictEqual(effInitial.backend, "claude");
assert.strictEqual(effInitial.modell, "claude-haiku-5-5");
assert.strictEqual(effInitial.effort, "high");
assert.strictEqual(effInitial.backendWechsel, false);
assert.strictEqual(effInitial.brauchtNeuenAbschnitt, false);

const effClaudeModell = folgeEffektivLogik(
  basisClaude,
  { modelGewaehlt: true, model: "claude-opus-5-5" },
  BACKENDS
);
assert.strictEqual(effClaudeModell.backend, "claude");
assert.strictEqual(effClaudeModell.modell, "claude-opus-5-5");
assert.strictEqual(effClaudeModell.effort, "high");
assert.strictEqual(effClaudeModell.brauchtNeuenAbschnitt, false);

const effZuDeepseek = folgeEffektivLogik(
  basisClaude,
  { backendGewaehlt: true, backend: "deepseek" },
  BACKENDS
);
assert.strictEqual(effZuDeepseek.backend, "deepseek");
assert.strictEqual(effZuDeepseek.modell, "deepseek-chat");
assert.strictEqual(effZuDeepseek.effort, "");
assert.strictEqual(effZuDeepseek.backendWechsel, true);
assert.strictEqual(effZuDeepseek.brauchtNeuenAbschnitt, true);

const effLocalBasis = { backend: "local", model: "ollama:qwen3:8b", effort: "medium" };
const effLocalOhneEffort = folgeEffektivLogik(
  effLocalBasis,
  { effortGewaehlt: true, effort: "" },
  BACKENDS
);
assert.strictEqual(effLocalOhneEffort.effort, "");
assert.strictEqual(effLocalOhneEffort.brauchtNeuenAbschnitt, false);

const effLocalZuLlama = folgeEffektivLogik(
  effLocalBasis,
  { modelGewaehlt: true, model: "llama:mistral" },
  BACKENDS
);
assert.strictEqual(effLocalZuLlama.modell, "llama:mistral");
assert.strictEqual(effLocalZuLlama.effort, "medium");
assert.strictEqual(effLocalZuLlama.brauchtNeuenAbschnitt, true);

// Noch nicht geladene Laufdaten dürfen kein Backend vorwählen.
assert.strictEqual(folgeEffektivLogik({}, {}, BACKENDS).backend, "");
assert.strictEqual(folgeEffektivLogik({backend: "claude"}, {}, BACKENDS).modell, "");
const expliziteWahl = {backendGewaehlt: true, backend: "codex", modelGewaehlt: true, model: "gewähltes-modell"};
const katalogLaedt = folgeEffektivLogik(basisClaude, expliziteWahl, [BACKENDS[0]]);
assert.strictEqual(katalogLaedt.backend, "codex");
assert.strictEqual(katalogLaedt.modell, "gewähltes-modell");

// ---------- EINREIHEN_MOEGLICH & sendeAktion ----------
assert.strictEqual(EINREIHEN_MOEGLICH, true);
const taste = (extra) =>
  Object.assign(
    { key: "Enter", ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, isComposing: false, keyCode: 13 },
    extra
  );
assert.strictEqual(
  sendeAktion(taste({ ctrlKey: true }), { alteBelegung: false, laeuft: true, einreihenMoeglich: EINREIHEN_MOEGLICH }),
  "einreihen"
);
assert.strictEqual(
  sendeAktion(taste({}), { alteBelegung: false, laeuft: true, einreihenMoeglich: EINREIHEN_MOEGLICH }),
  "senden"
);

console.log("gespraechsfluss ok");
