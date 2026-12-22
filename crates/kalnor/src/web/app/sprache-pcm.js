/* AudioWorklet: genau ein Kanal, zeitgewichtete Mittelung auf 16 kHz, PCM16.
   Kein Signal am Ausgang. Der feste Puffer begrenzt auch bei inaktivem UI-Thread
   die Aufnahme auf 60 Sekunden. Nur beim Stoppen gehen Samples an den Renderer. */
class SprachPcm extends AudioWorkletProcessor {
  constructor() {
    super();
    this.pcm = new Int16Array(16000 * 60);
    this.anzahl = 0;
    this.gewicht = 0;
    this.summe = 0;
    this.port.onmessage = ({ data }) => {
      if (data === "stop") this.abschliessen();
    };
  }

  abschliessen() {
    if (!this.pcm) return;
    this.port.postMessage({ pcm: this.pcm.buffer, anzahl: this.anzahl }, [this.pcm.buffer]);
    this.pcm = null;
  }

  process(inputs) {
    if (!this.pcm) return false;
    const kanal = inputs[0]?.[0];
    if (!kanal) return true;
    for (const wert of kanal) {
      let rest = 16000;
      while (rest > 0) {
        const teil = Math.min(rest, sampleRate - this.gewicht);
        this.summe += wert * teil;
        this.gewicht += teil;
        rest -= teil;
        if (this.gewicht === sampleRate) {
          const sample = Math.max(-1, Math.min(1, this.summe / sampleRate));
          this.pcm[this.anzahl++] = Math.round(sample * (sample < 0 ? 32768 : 32767));
          this.gewicht = 0;
          this.summe = 0;
          if (this.anzahl === this.pcm.length) {
            this.abschliessen();
            return false;
          }
        }
      }
    }
    return true;
  }
}
registerProcessor("kalnor-sprache", SprachPcm);
