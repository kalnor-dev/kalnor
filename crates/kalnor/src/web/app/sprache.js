import { tr } from "./dom.js";

/* Voice input with Push-to-Talk (hold button or Alt+Space) and click-to-toggle.
   Supports local whisper.cpp (/api/speech/transcribe) and optional Browser Web Speech API
   fallback with zero mandatory cloud dependency. */

const SPEECH_MODE_STORAGE = "kalnor.speech.mode.v1";

export function chooseSpeechEngine(preferredMode, localAvailable, webSpeechAvailable) {
  const mode = typeof preferredMode === "string" ? preferredMode : "auto";
  if (mode === "local") {
    return localAvailable ? "local" : "unavailable";
  }
  if (mode === "browser") {
    return webSpeechAvailable ? "browser" : "unavailable";
  }
  if (localAvailable) {
    return "local";
  }
  if (webSpeechAvailable) {
    return "browser";
  }
  return "unavailable";
}

function wav(pcm, anzahl) {
  if (!Number.isInteger(anzahl) || anzahl < 1 || anzahl > 960000 || pcm.byteLength < anzahl * 2) {
    throw new Error(tr("speech.no_audio", "The recording contains no usable audio data."));
  }
  const bytes = new ArrayBuffer(44 + anzahl * 2);
  const view = new DataView(bytes);
  const tag = (pos, text) => [...text].forEach((c, i) => view.setUint8(pos + i, c.charCodeAt(0)));
  tag(0, "RIFF");
  view.setUint32(4, bytes.byteLength - 8, true);
  tag(8, "WAVE");
  tag(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, 16000, true);
  view.setUint32(28, 32000, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  tag(36, "data");
  view.setUint32(40, anzahl * 2, true);
  const samples = new Int16Array(pcm, 0, anzahl);
  for (let i = 0; i < anzahl; i++) view.setInt16(44 + i * 2, samples[i], true);
  return new Blob([bytes], { type: "audio/wav" });
}

function einfuegen(feld, text) {
  const at = feld.selectionEnd ?? feld.value.length;
  const links = feld.value.slice(0, at);
  const rechts = feld.value.slice(at);
  const abstand =
    (links && !/\s$/u.test(links) ? " " : "") +
    text +
    (rechts && !/^\s/u.test(rechts) ? " " : "");
  feld.setRangeText(abstand, at, at, "end");
  feld.dispatchEvent(new Event("input", { bubbles: true }));
}

function geraetefehler(err) {
  switch (err?.name) {
    case "NotAllowedError":
      return tr("speech.mic_denied", "Microphone access was denied.");
    case "NotFoundError":
      return tr("speech.mic_not_found", "No microphone found.");
    case "NotReadableError":
      return tr("speech.mic_unavailable", "The microphone is unavailable.");
    default:
      return tr("speech.mic_start_failed", "Could not start microphone recording.");
  }
}

function loadSpeechMode() {
  try {
    const val = window.localStorage.getItem(SPEECH_MODE_STORAGE);
    if (val === "auto" || val === "local" || val === "browser") {
      return val;
    }
  } catch {
    // Storage unavailable.
  }
  return "auto";
}

function saveSpeechMode(mode) {
  try {
    window.localStorage.setItem(SPEECH_MODE_STORAGE, mode);
  } catch {
    // Storage unavailable.
  }
}

function getSpeechRecognitionCtor() {
  if (typeof window === "undefined") {
    return null;
  }
  return window.SpeechRecognition || window.webkitSpeechRecognition || null;
}

export function spracheEinrichten(api, kontext) {
  let aktiv = null;
  let localAvailable = true;
  let speechMode = loadSpeechMode();

  // Probe local whisper.cpp availability without blocking UI init.
  api("/api/speech/status")
    .then((res) => {
      if (res && typeof res.local_whisper_available === "boolean") {
        localAvailable = res.local_whisper_available;
      }
      syncModeHint();
    })
    .catch(() => {});

  function syncModeHint() {
    const info = document.getElementById("ein-sprache-info");
    if (!info) return;
    const hasWeb = Boolean(getSpeechRecognitionCtor());
    const engine = chooseSpeechEngine(speechMode, localAvailable, hasWeb);
    if (engine === "local") {
      info.textContent = tr("speech.engine_local_ready", "Active engine: local whisper.cpp (fully offline).");
    } else if (engine === "browser") {
      info.textContent = tr("speech.engine_browser_ready", "Active engine: Browser Web Speech API.");
    } else {
      info.textContent = tr("speech.engine_unavailable", "Neither local whisper.cpp nor Browser Web Speech API is available.");
    }
  }

  const modeSelect = document.getElementById("ein-sprache-modus");
  if (modeSelect) {
    modeSelect.value = speechMode;
    modeSelect.addEventListener("change", () => {
      const next = modeSelect.value;
      speechMode = next === "local" || next === "browser" ? next : "auto";
      saveSpeechMode(speechMode);
      syncModeHint();
    });
    syncModeHint();
  }

  function gueltig(s) {
    return (
      aktiv === s &&
      s.schluessel === kontext(s.feld.id) &&
      !document.hidden &&
      document.querySelector("dialog:modal") === s.feld.closest("dialog") &&
      !s.feld.disabled &&
      s.feld.getClientRects().length > 0
    );
  }

  function geraetZu(s) {
    clearTimeout(s.frist);
    if (s.recognition) {
      try {
        s.recognition.onresult = null;
        s.recognition.onerror = null;
        s.recognition.onend = null;
        s.recognition.abort();
      } catch {
        // Ignore abort errors.
      }
      s.recognition = null;
    }
    s.stream?.getTracks().forEach((track) => track.stop());
    s.stream = null;
    s.knoten?.disconnect();
    s.knoten = null;
    if (s.ton && s.ton.state !== "closed") s.ton.close().catch(() => {});
    s.ton = null;
  }

  function zustand(s, phase, meldung) {
    s.phase = phase;
    const aufnahme = phase === "aufnahme";
    s.knopf.ariaPressed = String(aufnahme);
    s.knopf.dataset.phase = phase;
    const label = aufnahme
      ? tr("speech.stop_label", "Stop recording and transcribe")
      : tr("speech.ptt_label", "Voice input (click or hold for Push-to-Talk, Alt+Space)");
    s.knopf.title = label;
    s.knopf.ariaLabel = label;
    s.knopf.disabled = phase === "erlaubnis" || phase === "verarbeiten";
    if (s.abbrechen) s.abbrechen.hidden = phase === "bereit";
    if (s.status) {
      s.status.textContent = meldung;
      s.status.hidden = !meldung;
    }
  }

  function beenden(meldung = "") {
    if (!aktiv) return;
    const s = aktiv;
    aktiv = null;
    clearInterval(s.wache);
    s.anfrage.abort();
    geraetZu(s);
    zustand(s, "bereit", meldung);
  }

  function stoppen(s) {
    if (aktiv !== s || s.phase !== "aufnahme") return;
    if (s.engine === "browser" && s.recognition) {
      zustand(s, "verarbeiten", tr("speech.transcribing", "Transcribing …"));
      clearTimeout(s.frist);
      s.frist = setTimeout(() => {
        if (aktiv === s) beenden();
      }, 3500);
      try {
        s.recognition.stop();
      } catch {
        beenden();
      }
      return;
    }
    zustand(s, "verarbeiten", tr("speech.transcribing", "Transcribing …"));
    clearTimeout(s.frist);
    s.knoten.port.postMessage("stop");
    s.stream.getTracks().forEach((track) => track.stop());
    s.frist = setTimeout(() => {
      if (aktiv === s) beenden(tr("speech.audio_read_failed", "Could not read audio data."));
    }, 3500);
  }

  async function verarbeiten(s, daten) {
    if (!gueltig(s)) {
      if (aktiv === s) beenden();
      return;
    }
    geraetZu(s);
    zustand(s, "verarbeiten", tr("speech.transcribing", "Transcribing …"));
    s.frist = setTimeout(() => {
      if (aktiv === s) beenden(tr("speech.timeout", "Transcription took too long."));
    }, 125000);
    try {
      const antwort = await api("/api/speech/transcribe", {
        method: "POST",
        mode: "same-origin",
        redirect: "error",
        headers: { "Content-Type": "audio/wav", "X-Kalnor": "1" },
        body: wav(daten.pcm, daten.anzahl),
        signal: s.anfrage.signal,
      });
      const text = typeof antwort?.text === "string" ? antwort.text.trim() : "";
      if (gueltig(s) && text) {
        einfuegen(s.feld, text);
        s.feld.focus();
      }
      if (aktiv === s) beenden(text ? "" : tr("speech.no_speech", "No speech was detected."));
    } catch (err) {
      if (aktiv === s) beenden(err.message || tr("speech.failed", "Transcription failed."));
    }
  }

  function startBrowserSpeech(s) {
    const Ctor = getSpeechRecognitionCtor();
    if (!Ctor) {
      beenden(tr("speech.unsupported", "This browser does not support microphone recording here."));
      return;
    }
    s.engine = "browser";
    const rec = new Ctor();
    rec.continuous = true;
    rec.interimResults = true;
    rec.lang = document.documentElement.lang === "de" ? "de-DE" : "en-US";
    let finalText = "";
    let lastInterim = "";
    s.recognition = rec;
    s.wache = setInterval(() => {
      if (!gueltig(s) && aktiv === s) beenden();
    }, 250);
    rec.onresult = (ev) => {
      if (aktiv !== s) return;
      let interim = "";
      for (let i = ev.resultIndex; i < ev.results.length; i += 1) {
        const seg = ev.results[i][0]?.transcript || "";
        if (ev.results[i].isFinal) {
          finalText += (finalText ? " " : "") + seg.trim();
        } else {
          interim += seg;
        }
      }
      lastInterim = interim.trim();
      const preview = (finalText + (lastInterim ? " " + lastInterim : "")).trim();
      if (s.status) {
        s.status.textContent = preview
          ? tr("speech.listening_preview", "Web Speech: {text}", { text: preview })
          : tr("speech.recording_browser", "Listening (Web Speech) … release or click to finish");
        s.status.hidden = false;
      }
    };
    rec.onerror = (ev) => {
      if (aktiv !== s) return;
      const errMsg =
        ev?.error === "not-allowed"
          ? tr("speech.mic_denied", "Microphone access was denied.")
          : tr("speech.failed", "Transcription failed.");
      beenden(errMsg);
    };
    rec.onend = () => {
      if (aktiv !== s) return;
      const clean = (finalText + (lastInterim ? " " + lastInterim : "")).trim();
      if (gueltig(s) && clean) {
        einfuegen(s.feld, clean);
        s.feld.focus();
      }
      beenden(clean ? "" : tr("speech.no_speech", "No speech was detected."));
    };
    try {
      rec.start();
      zustand(
        s,
        "aufnahme",
        tr("speech.recording_browser", "Listening (Web Speech) … release or click to finish")
      );
      s.frist = setTimeout(() => stoppen(s), 60000);
    } catch {
      beenden(tr("speech.mic_start_failed", "Could not start microphone recording."));
    }
  }

  async function starten(feld, knopf, abbrechen, status, isPtt) {
    if (aktiv?.feld === feld) {
      if (!isPtt) stoppen(aktiv);
      return;
    }
    beenden();
    if (!feld || feld.disabled || !feld.getClientRects().length) return;
    const s = {
      feld,
      knopf,
      abbrechen,
      status,
      schluessel: kontext(feld.id),
      anfrage: new AbortController(),
      engine: "local",
      ptt: Boolean(isPtt),
    };
    aktiv = s;
    const engine = chooseSpeechEngine(speechMode, localAvailable, Boolean(getSpeechRecognitionCtor()));
    if (engine === "browser") {
      startBrowserSpeech(s);
      return;
    }
    if (
      engine === "unavailable" ||
      !navigator.mediaDevices?.getUserMedia ||
      !window.AudioContext ||
      !window.AudioWorkletNode
    ) {
      if (getSpeechRecognitionCtor() && speechMode !== "local") {
        startBrowserSpeech(s);
        return;
      }
      beenden(tr("speech.unsupported", "This browser does not support microphone recording here."));
      return;
    }
    zustand(s, "erlaubnis", tr("speech.requesting", "Requesting microphone access …"));
    s.wache = setInterval(() => {
      if (!gueltig(s) && aktiv === s) beenden();
    }, 250);
    try {
      s.ton = new AudioContext();
      const bereit = Promise.all([
        s.ton.resume(),
        s.ton.audioWorklet.addModule("/app/sprache-pcm.js"),
      ]);
      const geraet = navigator.mediaDevices
        .getUserMedia({ audio: { channelCount: { ideal: 1 } }, video: false })
        .then((stream) => {
          if (!gueltig(s)) stream.getTracks().forEach((track) => track.stop());
          else s.stream = stream;
        });
      await Promise.all([bereit, geraet]);
      if (!gueltig(s) || !s.stream || s.pttReleased) {
        if (aktiv === s) beenden();
        return;
      }
      const quelle = s.ton.createMediaStreamSource(s.stream);
      s.knoten = new AudioWorkletNode(s.ton, "kalnor-sprache", {
        channelCount: 1,
        channelCountMode: "explicit",
      });
      s.knoten.port.onmessage = ({ data }) => verarbeiten(s, data);
      s.knoten.onprocessorerror = () => {
        if (aktiv === s) beenden(tr("speech.audio_read_failed", "Could not read audio data."));
      };
      s.stream.getAudioTracks()[0].addEventListener("ended", () => {
        if (aktiv === s && s.phase === "aufnahme") stoppen(s);
      });
      quelle.connect(s.knoten).connect(s.ton.destination);
      zustand(
        s,
        "aufnahme",
        isPtt
          ? tr("speech.recording_ptt", "Push-to-Talk active … release to transcribe")
          : tr("speech.recording", "Recording · max 60 seconds")
      );
      s.frist = setTimeout(() => stoppen(s), 60000);
    } catch (err) {
      if (aktiv === s) beenden(geraetefehler(err));
    }
  }

  const controlsByField = new Map();
  for (const knopf of document.querySelectorAll("[data-sprache-feld]")) {
    const id = knopf.dataset.spracheFeld;
    const feld = document.getElementById(id);
    const abbrechen = document.querySelector('[data-sprache-abbruch="' + id + '"]');
    const status = document.querySelector('[data-sprache-status="' + id + '"]');
    controlsByField.set(id, { feld, knopf, abbrechen, status });

    let holdTimer = null;
    let holdTriggered = false;

    knopf.addEventListener("pointerdown", (e) => {
      if (!e.isTrusted || e.button !== 0 || aktiv?.feld === feld) return;
      holdTriggered = false;
      clearTimeout(holdTimer);
      try {
        knopf.setPointerCapture(e.pointerId);
      } catch {
        // Ignore if capture is not supported.
      }
      holdTimer = setTimeout(() => {
        holdTriggered = true;
        starten(feld, knopf, abbrechen, status, true);
      }, 260);
    });
    const releasePtt = () => {
      clearTimeout(holdTimer);
      if (holdTriggered && aktiv && aktiv.feld === feld) {
        aktiv.pttReleased = true;
        if (aktiv.phase === "aufnahme") {
          stoppen(aktiv);
        } else if (aktiv.phase === "erlaubnis") {
          beenden();
        }
      }
    };
    knopf.addEventListener("pointerup", releasePtt);
    knopf.addEventListener("pointercancel", releasePtt);
    knopf.addEventListener("click", (e) => {
      if (!e.isTrusted) return;
      if (holdTriggered) {
        holdTriggered = false;
        return;
      }
      starten(feld, knopf, abbrechen, status, false);
    });
    if (abbrechen) {
      abbrechen.addEventListener("click", () => beenden());
    }
    knopf.title = tr("speech.ptt_label", "Voice input (click or hold for Push-to-Talk, Alt+Space)");
    knopf.ariaLabel = knopf.title;
    knopf.hidden = false;
  }

  // Keyboard Push-to-Talk: hold Alt+Space while focused in a prompt field.
  document.addEventListener("keydown", (e) => {
    if (e.code === "Space" && e.altKey && !e.ctrlKey && !e.metaKey && !e.repeat) {
      const target = document.activeElement;
      if (target && controlsByField.has(target.id)) {
        e.preventDefault();
        const c = controlsByField.get(target.id);
        starten(c.feld, c.knopf, c.abbrechen, c.status, true);
      }
    }
    if (e.key === "Escape" && aktiv) {
      e.preventDefault();
      e.stopImmediatePropagation();
      beenden();
    }
  }, true);

  document.addEventListener("keyup", (e) => {
    if ((e.code === "Space" || e.key === "Alt") && aktiv && aktiv.ptt) {
      aktiv.pttReleased = true;
      if (aktiv.phase === "aufnahme") {
        stoppen(aktiv);
      } else if (aktiv.phase === "erlaubnis") {
        beenden();
      }
    }
  }, true);

  window.addEventListener("hashchange", () => beenden());
  window.addEventListener("pagehide", () => beenden());
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) beenden();
  });
  document.getElementById("dlg-neu")?.addEventListener("close", () => beenden());

  return beenden;
}
