type Handler = (...args: any[]) => void;

export class Emitter {
  private handlers = new Map<string, Handler[]>();

  /** Registriert einen Handler und liefert eine Funktion zum Abmelden. */
  on(event: string, fn: Handler): () => void {
    const liste = this.handlers.get(event) ?? [];
    liste.push(fn);
    this.handlers.set(event, liste);
    return () => {
      const i = liste.indexOf(fn);
      if (i >= 0) liste.splice(i, 1);
    };
  }

  emit(event: string, ...args: any[]): void {
    for (const fn of this.handlers.get(event) ?? []) fn(...args);
  }
}
