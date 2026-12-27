import { readFile } from "node:fs";

export interface Posten {
  kategorie: string;
  menge: number;
  preis: number;
}

export type Summen = Record<string, number>;
type Rueckruf = (err: Error | null, summen?: Summen) => void;

/** Liest eine JSON-Datei mit Posten und summiert menge * preis je Kategorie. */
export function leseInventar(pfad: string, cb: Rueckruf): void {
  readFile(pfad, "utf8", (err, text) => {
    if (err) return cb(new Error(`Datei nicht lesbar: ${pfad}`));
    let daten: unknown;
    try {
      daten = JSON.parse(text);
    } catch {
      return cb(new Error(`Ungueltiges JSON: ${pfad}`));
    }
    if (!Array.isArray(daten)) return cb(new Error("Inventar muss ein Array sein"));
    const summen: Summen = {};
    for (const p of daten as Posten[]) {
      summen[p.kategorie] = (summen[p.kategorie] ?? 0) + p.menge * p.preis;
    }
    cb(null, summen);
  });
}

/** Liest mehrere Dateien nacheinander und addiert die Summen. Stoppt beim ersten Fehler. */
export function fasseZusammen(pfade: string[], cb: Rueckruf): void {
  const gesamt: Summen = {};
  const weiter = (i: number): void => {
    if (i >= pfade.length) return cb(null, gesamt);
    leseInventar(pfade[i], (err, s) => {
      if (err) return cb(err);
      for (const [k, v] of Object.entries(s!)) gesamt[k] = (gesamt[k] ?? 0) + v;
      weiter(i + 1);
    });
  };
  weiter(0);
}
