//! Anzeige-Pfad eines Stroms (Paket R23): sichtbare Textdeltas laufen durch den
//! Markup-Filter (Rettung von Textaufrufen) und den Geheimnisfilter mit Haltepuffer, bevor
//! sie in die Live-Datei und die Rohstrom-Diagnose gehen. Reasoning kommt hier nie an.

use std::time::{Duration, Instant};

use kalnor_security::DeltaFilter;

use crate::live::LiveDatei;
use crate::textaufruf::MARKEN;

/// Haelt Werkzeug-Markup (Qwen-XML, Hermes-JSON) aus der Anzeige heraus: ab der ersten
/// Marke wird nichts mehr ausgegeben. Eine angefangene Marke am Ende wird zurueckgehalten.
#[derive(Default)]
pub struct MarkupFilter {
    rest: String,
    gesperrt: bool,
}

impl MarkupFilter {
    /// Erzeugt einen neuen, leeren Markup-Filter.
    #[must_use]
    pub fn neu() -> Self {
        Self::default()
    }

    /// Nimmt ein Delta an; liefert den anzeigbaren Teil.
    pub fn push(&mut self, delta: &str) -> String {
        if self.gesperrt {
            return String::new();
        }
        self.rest.push_str(delta);
        if let Some(pos) = MARKEN.iter().filter_map(|m| self.rest.find(m)).min() {
            let frei = self.rest[..pos].to_owned();
            self.rest.clear();
            self.gesperrt = true;
            return frei;
        }
        // Eine angefangene Marke (`<tool`) bleibt im Puffer.
        let halten = self.rest.rfind('<').map_or(0, |idx| {
            let ende = &self.rest[idx..];
            if MARKEN.iter().any(|m| m.starts_with(ende)) {
                ende.len()
            } else {
                0
            }
        });
        let frei_bis = self.rest.len() - halten;
        let frei = self.rest[..frei_bis].to_owned();
        self.rest.drain(..frei_bis);
        frei
    }

    /// Ende des Segments: ein angefangenes `<` ohne Marke ist Text.
    pub fn ende(&mut self) -> String {
        if self.gesperrt {
            return String::new();
        }
        std::mem::take(&mut self.rest)
    }
}

/// Bereitet Textdeltas fuer Live-Datei und Rohstrom-Diagnose auf.
pub struct AnzeigeStrom {
    live: Option<LiveDatei>,
    markup_aktiv: bool,
    markup: MarkupFilter,
    delta: DeltaFilter,
    seg: u64,
    chunk: String,
    chunk_zahl: u32,
    chunk_seit: Instant,
}

/// Ereignisse je Diagnosezeile des Rohstroms.
const CHUNK_ZAHL: u32 = 20;
const CHUNK_ZEIT: Duration = Duration::from_secs(1);

impl AnzeigeStrom {
    /// `live`: die Live-Datei, falls es eine gibt; `markup`: Rettung von Textaufrufen aktiv.
    #[must_use]
    pub fn neu(live: Option<LiveDatei>, markup: bool) -> Self {
        AnzeigeStrom {
            live,
            markup_aktiv: markup,
            markup: MarkupFilter::neu(),
            delta: DeltaFilter::neu(),
            seg: 0,
            chunk: String::new(),
            chunk_zahl: 0,
            chunk_seit: Instant::now(),
        }
    }

    /// Beginn eines Segments (einer Modellanfrage).
    pub fn start(&mut self) {
        self.markup = MarkupFilter::neu();
        self.delta = DeltaFilter::neu();
        if let Some(live) = &mut self.live {
            live.start(self.seg);
        }
    }

    fn ausgeben(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(live) = &mut self.live {
            live.text(self.seg, text);
        }
        self.chunk.push_str(text);
        self.chunk_zahl += 1;
    }

    /// Ein sichtbares Delta des Transports.
    pub fn text(&mut self, roh: &str) {
        let frei = if self.markup_aktiv {
            self.markup.push(roh)
        } else {
            roh.to_owned()
        };
        let gefiltert = self.delta.push(&frei);
        self.ausgeben(&gefiltert);
    }

    /// Takt des Transports.
    pub fn takt(&mut self) {
        if let Some(live) = &mut self.live {
            live.takt();
        }
    }

    /// Ende des Segments: Reste (gefiltert) freigeben, `ende` in die Live-Datei schreiben.
    /// `grund`: `fertig`, `abbruch` oder `fehler`.
    pub fn ende(&mut self, grund: &str) {
        let rest = if self.markup_aktiv {
            self.markup.ende()
        } else {
            String::new()
        };
        let mut gefiltert = self.delta.push(&rest);
        gefiltert.push_str(&self.delta.ende());
        self.ausgeben(&gefiltert);
        if let Some(live) = &mut self.live {
            live.ende(self.seg, grund);
        }
        self.seg += 1;
    }

    /// Diagnosezeile des Rohstroms: der bisher gefilterte Text, wenn 20 Ereignisse oder
    /// 1 s erreicht sind (oder `erzwingen`).
    pub fn chunk_nehmen(&mut self, erzwingen: bool) -> Option<(String, u32)> {
        if self.chunk.is_empty() {
            self.chunk_seit = Instant::now();
            return None;
        }
        if !erzwingen && self.chunk_zahl < CHUNK_ZAHL && self.chunk_seit.elapsed() < CHUNK_ZEIT {
            return None;
        }
        self.chunk_seit = Instant::now();
        let zahl = std::mem::take(&mut self.chunk_zahl);
        Some((std::mem::take(&mut self.chunk), zahl))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_filter_sperrt_ab_der_marke_und_haelt_angefangene_marken() {
        let text = "Ich lese die Datei. <tool_call>{\"name\":\"x\"}</tool_call> nachher";
        for breite in 1..=text.len() {
            let mut f = MarkupFilter::neu();
            let mut aus = String::new();
            for stueck in text.as_bytes().chunks(breite) {
                aus.push_str(&f.push(std::str::from_utf8(stueck).expect("ascii")));
            }
            aus.push_str(&f.ende());
            assert_eq!(aus, "Ich lese die Datei. ", "Breite {breite}");
        }
        let mut f = MarkupFilter::neu();
        let mut aus = f.push("a < b und <b>fett</b> <");
        aus.push_str(&f.ende());
        assert_eq!(aus, "a < b und <b>fett</b> <");
    }
}
