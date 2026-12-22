export interface Seite<T> {
  items: T[];
  seite: number;
  seitenGesamt: number;
  hatNaechste: boolean;
}

/** Liefert eine Seite der Liste. Seitennummern beginnen bei 1. */
export function paginate<T>(items: T[], seite: number, proSeite: number): Seite<T> {
  const seitenGesamt = Math.floor(items.length / proSeite);
  const start = seite * proSeite;
  return {
    items: items.slice(start, start + proSeite),
    seite,
    seitenGesamt,
    hatNaechste: seite < seitenGesamt,
  };
}
