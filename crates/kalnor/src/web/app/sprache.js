import { tr } from "./dom.js";

/* Lokales Diktat. Es existiert höchstens eine Aufnahme/Transkription. Nur der
   nach wie vor sichtbare Ausgangsentwurf bekommt Text, nie ein anderer Auftrag. */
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
  // Auch eine aktive Textauswahl bleibt erhalten. Der Cursor darf zwischen
  // Aufnahme und Ergebnis wandern, und Tippen während der Erkennung bleibt möglich.
  const at = feld.selectionEnd ?? feld.value.length;
  const links = feld.value.slice(0, at);
  const rechts = feld.value.slice(at);
  const abstand = (links && !/\s$/u.test(links) ? " " : "") + text +
    (rechts && !/^\s/u.test(rechts) ? " " : "");
  feld.setRangeText(abstand, at, at, "end");
  feld.dispatchEvent(new Event("input", { bubbles: true }));
}

function geraetefehler(err) {
  switch (err?.name) {
    case "NotAllowedError": return tr("speech.mic_denied", "Microphone access was denied.");
    case "NotFoundError": return tr("speech.mic_not_found", "No microphone found.");
    case "NotReadableError": return tr("speech.mic_unavailable", "The microphone is unavailable.");
    default: return tr("speech.mic_start_failed", "Could not start microphone recording.");
  }
}

/** Bindet Diktat an Auftragsfelder. Der zurückgegebene Abbruch verwirft auch
    verspätet eintreffende Gerätefreigaben, Audioframes und Netzwerkantworten. */
export function spracheEinrichten(api, kontext) {
  let aktiv = null;
  function gueltig(s) {
    return aktiv === s && s.schluessel === kontext(s.feld.id) && !document.hidden &&
      document.querySelector("dialog:modal") === s.feld.closest("dialog") &&
      !s.feld.disabled && s.feld.getClientRects().length > 0;
  }
  function geraetZu(s) {
    clearTimeout(s.frist);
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
    s.knopf.setAttribute("aria-pressed", String(aufnahme));
    s.knopf.dataset.phase = phase;
    const label = aufnahme
      ? tr("speech.stop_label", "Stop recording and transcribe")
      : tr("speech.start_label", "Start voice input");
    s.knopf.title = label;
    s.knopf.setAttribute("aria-label", label);
    s.knopf.disabled = phase === "erlaubnis" || phase === "verarbeiten";
    s.abbrechen.hidden = phase === "bereit";
    s.status.textContent = meldung;
    s.status.hidden = !meldung;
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
        method: "POST", mode: "same-origin", redirect: "error", headers: { "Content-Type": "audio/wav", "X-Kalnor": "1" },
        body: wav(daten.pcm, daten.anzahl), signal: s.anfrage.signal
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
  async function starten(feld, knopf, abbrechen, status) {
    if (aktiv?.feld === feld) return stoppen(aktiv);
    beenden();
    if (feld.disabled || !feld.getClientRects().length) return;
    const s = { feld, knopf, abbrechen, status, schluessel: kontext(feld.id), anfrage: new AbortController() };
    aktiv = s;
    if (!navigator.mediaDevices?.getUserMedia || !window.AudioContext || !window.AudioWorkletNode) {
      beenden(tr("speech.unsupported", "This browser does not support microphone recording here."));
      return;
    }
    zustand(s, "erlaubnis", tr("speech.requesting", "Requesting microphone access …"));
    s.wache = setInterval(() => { if (!gueltig(s) && aktiv === s) beenden(); }, 250);
    try {
      s.ton = new AudioContext();
      const bereit = Promise.all([s.ton.resume(), s.ton.audioWorklet.addModule("/app/sprache-pcm.js")]);
      const geraet = navigator.mediaDevices.getUserMedia({ audio: { channelCount: { ideal: 1 } }, video: false })
        .then((stream) => {
          if (!gueltig(s)) stream.getTracks().forEach((track) => track.stop());
          else s.stream = stream;
        });
      await Promise.all([bereit, geraet]);
      if (!gueltig(s) || !s.stream) {
        if (aktiv === s) beenden();
        return;
      }
      const quelle = s.ton.createMediaStreamSource(s.stream);
      s.knoten = new AudioWorkletNode(s.ton, "kalnor-sprache", { channelCount: 1, channelCountMode: "explicit" });
      s.knoten.port.onmessage = ({ data }) => verarbeiten(s, data);
      s.knoten.onprocessorerror = () => { if (aktiv === s) beenden(tr("speech.audio_read_failed", "Could not read audio data.")); };
      s.stream.getAudioTracks()[0].addEventListener("ended", () => {
        if (aktiv === s && s.phase === "aufnahme") stoppen(s);
      });
      quelle.connect(s.knoten).connect(s.ton.destination);
      zustand(s, "aufnahme", tr("speech.recording", "Recording · max 60 seconds"));
      s.frist = setTimeout(() => stoppen(s), 60000);
    } catch (err) {
      if (aktiv === s) beenden(geraetefehler(err));
    }
  }
  for (const knopf of document.querySelectorAll("[data-sprache-feld]")) {
    const id = knopf.dataset.spracheFeld;
    const feld = document.getElementById(id);
    const abbrechen = document.querySelector('[data-sprache-abbruch="' + id + '"]');
    const status = document.querySelector('[data-sprache-status="' + id + '"]');
    knopf.addEventListener("click", (e) => { if (e.isTrusted) starten(feld, knopf, abbrechen, status); });
    abbrechen.addEventListener("click", () => beenden());
    knopf.hidden = false;
  }
  window.addEventListener("hashchange", () => beenden());
  window.addEventListener("pagehide", () => beenden());
  document.addEventListener("visibilitychange", () => { if (document.hidden) beenden(); });
  document.getElementById("dlg-neu")?.addEventListener("close", () => beenden());
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && aktiv) {
      e.preventDefault();
      e.stopImmediatePropagation();
      beenden();
    }
  }, true);
  return beenden;
}
