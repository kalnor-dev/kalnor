//! SSE-Leser und Aggregation fuer Chat-Completions-Stroeme (Paket R23). Reine Funktionen
//! ohne Netz: der Transport fuettert Bytes, bekommt Rahmen und sichtbare Textdeltas.
//!
//! Der Strom wird zum selben Objekt aggregiert, das sonst der JSON-Body liefert
//! (`choices[0].message`, `usage`, `id`, `model`); alles dahinter bleibt unveraendert.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

/// Laengste zulaessige Zeile des Stroms.
pub const ZEILE_MAX: usize = 1024 * 1024;
/// Obergrenze fuer Text, Reasoning und Werkzeugargumente zusammen (wie die Antwortgrenze
/// von `ureq::read_to_string`).
pub const AGGREGAT_MAX: usize = 10 * 1024 * 1024;

/// Protokollfehler im Strom.
#[derive(Debug, Clone, PartialEq)]
pub enum StromFehler {
    /// Ungueltiges UTF-8 oder JSON, zu lange Zeile.
    Ungueltig(&'static str),
    /// Das Aggregat uebersteigt [`AGGREGAT_MAX`].
    ZuGross,
    /// Ein `data:`-Rahmen mit `error`-Objekt (Anbieterfehler mitten im Strom).
    Fehlerrahmen(Value),
}

/// Ein vollstaendiger SSE-Rahmen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rahmen {
    /// Der `data`-Inhalt (mehrzeilige Daten mit `\n` verbunden).
    Daten(String),
    /// `data: [DONE]`.
    Fertig,
}

/// Zeilenweiser SSE-Leser (`\n` und `\r\n`).
#[derive(Default)]
pub struct SseLeser {
    zeile: Vec<u8>,
    daten: Vec<String>,
    /// Summe der `data`-Zeilen des angefangenen Rahmens (je Zeile mindestens 1).
    daten_groesse: usize,
    hat_daten: bool,
}

impl SseLeser {
    /// Erzeugt einen neuen, leeren SSE-Leser.
    #[must_use]
    pub fn neu() -> Self {
        Self::default()
    }

    /// Nimmt Bytes an; liefert die dadurch vollstaendig gewordenen Rahmen.
    ///
    /// # Errors
    ///
    /// Liefert `StromFehler::Ungueltig`, wenn Zeilenlaenge, Rahmenlaenge oder
    /// UTF-8-Kodierung verletzt sind.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Rahmen>, StromFehler> {
        let mut rahmen = Vec::new();
        for &b in bytes {
            if b == b'\n' {
                let zeile = std::mem::take(&mut self.zeile);
                self.zeile_verarbeiten(&zeile, &mut rahmen)?;
            } else {
                if self.zeile.len() >= ZEILE_MAX {
                    return Err(StromFehler::Ungueltig("zeile"));
                }
                self.zeile.push(b);
            }
        }
        Ok(rahmen)
    }

    /// Ende der Verbindung: ein angefangener Rahmen ohne Leerzeile wird noch ausgegeben.
    ///
    /// # Errors
    ///
    /// Liefert `StromFehler::Ungueltig`, wenn die abschliessende Zeile ungueltiges
    /// UTF-8 enthaelt oder die Rahmenlaenge ueberschreitet.
    pub fn ende(&mut self) -> Result<Vec<Rahmen>, StromFehler> {
        let mut rahmen = Vec::new();
        if !self.zeile.is_empty() {
            let zeile = std::mem::take(&mut self.zeile);
            self.zeile_verarbeiten(&zeile, &mut rahmen)?;
        }
        self.rahmen_abschliessen(&mut rahmen);
        Ok(rahmen)
    }

    fn zeile_verarbeiten(
        &mut self,
        zeile: &[u8],
        rahmen: &mut Vec<Rahmen>,
    ) -> Result<(), StromFehler> {
        let zeile = zeile.strip_suffix(b"\r").unwrap_or(zeile);
        if zeile.is_empty() {
            self.rahmen_abschliessen(rahmen);
            return Ok(());
        }
        // Kommentare (Keep-Alive) und andere Felder als `data` sind ohne Wirkung.
        let Some(wert) = zeile.strip_prefix(b"data") else {
            return Ok(());
        };
        let wert = match wert.first() {
            Some(b':') => &wert[1..],
            None => wert,
            Some(_) => return Ok(()),
        };
        let wert = wert.strip_prefix(b" ").unwrap_or(wert);
        let text = std::str::from_utf8(wert).map_err(|_| StromFehler::Ungueltig("utf8"))?;
        // Ein Rahmen ohne Leerzeile darf nicht unbegrenzt wachsen.
        self.daten_groesse = self.daten_groesse.saturating_add(text.len().max(1));
        if self.daten_groesse > ZEILE_MAX {
            return Err(StromFehler::Ungueltig("rahmen"));
        }
        self.daten.push(text.to_owned());
        self.hat_daten = true;
        Ok(())
    }

    fn rahmen_abschliessen(&mut self, rahmen: &mut Vec<Rahmen>) {
        if !self.hat_daten {
            return;
        }
        self.hat_daten = false;
        self.daten_groesse = 0;
        let text = std::mem::take(&mut self.daten).join("\n");
        if text.trim() == "[DONE]" {
            rahmen.push(Rahmen::Fertig);
        } else {
            rahmen.push(Rahmen::Daten(text));
        }
    }
}

/// Unterdrueckt `<think>...</think>` ueber Chunkgrenzen; gleichwertig zu `think_entfernen`
/// auf dem Gesamttext (ein ungeschlossenes `<think>` verwirft den Rest).
#[derive(Default)]
pub struct ThinkFilter {
    im_think: bool,
    rest: String,
}

const THINK_AUF: &str = "<think>";
const THINK_ZU: &str = "</think>";

/// Laenge des laengsten echten Praefixes von `marke`, mit dem `text` endet.
fn praefix_am_ende(text: &str, marke: &str) -> usize {
    (1..marke.len())
        .rev()
        .find(|&k| text.ends_with(&marke[..k]))
        .unwrap_or(0)
}

impl ThinkFilter {
    /// Erzeugt einen neuen `<think>`-Filter.
    #[must_use]
    pub fn neu() -> Self {
        Self::default()
    }

    /// Nimmt ein Delta an und liefert den sichtbaren Text.
    pub fn push(&mut self, delta: &str) -> String {
        self.rest.push_str(delta);
        let mut aus = String::new();
        loop {
            if self.im_think {
                if let Some(p) = self.rest.find(THINK_ZU) {
                    self.rest.drain(..p + THINK_ZU.len());
                    self.im_think = false;
                } else {
                    let halten = praefix_am_ende(&self.rest, THINK_ZU);
                    let weg = self.rest.len() - halten;
                    self.rest.drain(..weg);
                    break;
                }
            } else if let Some(p) = self.rest.find(THINK_AUF) {
                aus.push_str(&self.rest[..p]);
                self.rest.drain(..p + THINK_AUF.len());
                self.im_think = true;
            } else {
                let halten = praefix_am_ende(&self.rest, THINK_AUF);
                let frei = self.rest.len() - halten;
                aus.push_str(&self.rest[..frei]);
                self.rest.drain(..frei);
                break;
            }
        }
        aus
    }

    /// Ende des Stroms: ein angefangenes Tag ist Text; ein offener Think-Block bleibt weg.
    pub fn ende(&mut self) -> String {
        if self.im_think {
            self.rest.clear();
            return String::new();
        }
        std::mem::take(&mut self.rest)
    }
}

#[derive(Default)]
struct Aufruf {
    id: String,
    name: String,
    argumente: String,
}

/// Aggregat eines Stroms.
#[derive(Default)]
pub struct Aggregat {
    id: Option<String>,
    modell: Option<String>,
    text: String,
    reasoning: String,
    aufrufe: BTreeMap<usize, Aufruf>,
    finish_reason: Option<String>,
    usage: Option<Value>,
    groesse: usize,
    inhalt: bool,
    think: Option<ThinkFilter>,
}

impl Aggregat {
    /// `think_filtern`: `<think>`-Bloecke aus den sichtbaren Deltas entfernen (Profil
    /// `NichtAusgeben`); das Aggregat selbst behaelt den Rohtext.
    #[must_use]
    pub fn neu(think_filtern: bool) -> Self {
        Aggregat {
            think: think_filtern.then(ThinkFilter::neu),
            ..Aggregat::default()
        }
    }

    /// Kam schon Inhalt (Text, Reasoning oder ein Werkzeugaufruf-Fragment)?
    #[must_use]
    pub fn inhalt_gesehen(&self) -> bool {
        self.inhalt
    }

    /// Hat der Strom ein `finish_reason` gemeldet?
    #[must_use]
    pub fn hat_ende(&self) -> bool {
        self.finish_reason.is_some()
    }

    /// Hat der Strom bereits Nutzungsdaten (`usage`) geliefert?
    #[must_use]
    pub fn hat_usage(&self) -> bool {
        self.usage.is_some()
    }

    fn zaehlen(&mut self, n: usize) -> Result<(), StromFehler> {
        self.groesse = self.groesse.saturating_add(n);
        if self.groesse > AGGREGAT_MAX {
            return Err(StromFehler::ZuGross);
        }
        Ok(())
    }

    /// Verarbeitet den JSON-Inhalt eines `data`-Rahmens; liefert den sichtbaren Textdelta.
    ///
    /// # Errors
    ///
    /// Liefert `StromFehler::Ungueltig` bei ungueltigem JSON,
    /// `StromFehler::Fehlerrahmen` bei eingebettetem Fehlerobjekt oder
    /// `StromFehler::ZuGross` bei Ueberschreiten der Aggregatgrenze.
    pub fn rahmen(&mut self, json_text: &str) -> Result<Option<String>, StromFehler> {
        let chunk: Value =
            serde_json::from_str(json_text).map_err(|_| StromFehler::Ungueltig("json"))?;
        if let Some(fehler) = chunk.get("error")
            && !fehler.is_null()
        {
            return Err(StromFehler::Fehlerrahmen(fehler.clone()));
        }
        if self.id.is_none() {
            self.id = chunk
                .get("id")
                .and_then(Value::as_str)
                .filter(|wert| !wert.is_empty())
                .map(str::to_owned);
        }
        if self.modell.is_none() {
            self.modell = chunk
                .get("model")
                .and_then(Value::as_str)
                .filter(|wert| !wert.is_empty())
                .map(str::to_owned);
        }
        let choice = chunk.pointer("/choices/0");
        if let Some(usage) = chunk
            .get("usage")
            .or_else(|| choice.and_then(|c| c.get("usage")))
            && usage.is_object()
        {
            self.usage = Some(usage.clone());
        }
        let Some(choice) = choice else {
            return Ok(None);
        };
        if let Some(grund) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(grund.to_owned());
        }
        let Some(delta) = choice.get("delta") else {
            return Ok(None);
        };
        if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str)
            && !reasoning.is_empty()
        {
            self.zaehlen(reasoning.len())?;
            self.inhalt = true;
            self.reasoning.push_str(reasoning);
        }
        if let Some(aufrufe) = delta.get("tool_calls").and_then(Value::as_array) {
            for (position, aufruf) in aufrufe.iter().enumerate() {
                let index = aufruf
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|i| usize::try_from(i).ok())
                    .unwrap_or(position);
                let eintrag = self.aufrufe.entry(index).or_default();
                let mut gross = 0;
                if let Some(id) = aufruf.get("id").and_then(Value::as_str)
                    && eintrag.id.is_empty()
                {
                    eintrag.id = id.to_owned();
                    gross += id.len();
                }
                if let Some(name) = aufruf.pointer("/function/name").and_then(Value::as_str)
                    && eintrag.name.is_empty()
                {
                    eintrag.name = name.to_owned();
                    gross += name.len();
                }
                let args = aufruf
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                eintrag.argumente.push_str(&args);
                self.zaehlen(args.len() + 16 + gross)?;
                self.inhalt = true;
            }
        }
        let Some(inhalt) = delta.get("content").and_then(Value::as_str) else {
            return Ok(None);
        };
        if inhalt.is_empty() {
            return Ok(None);
        }
        self.zaehlen(inhalt.len())?;
        self.inhalt = true;
        self.text.push_str(inhalt);
        let sichtbar = match &mut self.think {
            Some(filter) => filter.push(inhalt),
            None => inhalt.to_owned(),
        };
        Ok((!sichtbar.is_empty()).then_some(sichtbar))
    }

    /// Reguelaeres Ende: Rest des Think-Filters (ein angefangenes Tag ist Text).
    pub fn text_ende(&mut self) -> String {
        self.think
            .as_mut()
            .map(ThinkFilter::ende)
            .unwrap_or_default()
    }

    /// Bisher aufgelaufener Rohtext (fuer Teiltext nach Abbruch).
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// `id` und `model` aus dem ersten Chunk.
    #[must_use]
    pub fn kennung(&self) -> (Option<&str>, Option<&str>) {
        (self.id.as_deref(), self.modell.as_deref())
    }

    /// Das synthetische Antwortobjekt, wie es der JSON-Body geliefert haette.
    #[must_use]
    pub fn koerper(&self) -> Value {
        let mut message = Map::new();
        message.insert("role".to_owned(), json!("assistant"));
        let hat_aufrufe = !self.aufrufe.is_empty();
        message.insert(
            "content".to_owned(),
            if self.text.is_empty() && hat_aufrufe {
                Value::Null
            } else {
                json!(self.text)
            },
        );
        if !self.reasoning.is_empty() {
            message.insert("reasoning_content".to_owned(), json!(self.reasoning));
        }
        if hat_aufrufe {
            let liste: Vec<Value> = self
                .aufrufe
                .iter()
                .map(|(index, aufruf)| {
                    let id = if aufruf.id.is_empty() {
                        format!("call_{index}")
                    } else {
                        aufruf.id.clone()
                    };
                    json!({
                        "id": id,
                        "type": "function",
                        "function": {"name": aufruf.name, "arguments": aufruf.argumente}
                    })
                })
                .collect();
            message.insert("tool_calls".to_owned(), Value::Array(liste));
        }
        let mut koerper = Map::new();
        if let Some(id) = &self.id {
            koerper.insert("id".to_owned(), json!(id));
        }
        if let Some(modell) = &self.modell {
            koerper.insert("model".to_owned(), json!(modell));
        }
        koerper.insert(
            "choices".to_owned(),
            json!([{
                "index": 0,
                "finish_reason": self.finish_reason,
                "message": Value::Object(message),
            }]),
        );
        if let Some(usage) = &self.usage {
            koerper.insert("usage".to_owned(), usage.clone());
        }
        Value::Object(koerper)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rahmen_von(eingabe: &str, breite: usize) -> Vec<Rahmen> {
        let mut leser = SseLeser::neu();
        let mut aus = Vec::new();
        for stueck in eingabe.as_bytes().chunks(breite) {
            aus.extend(leser.push(stueck).expect("push"));
        }
        aus.extend(leser.ende().expect("ende"));
        aus
    }

    #[test]
    fn leser_zerlegt_an_jeder_bytegrenze_gleich() {
        let eingabe = ": keep-alive\r\n\r\nevent: x\ndata: {\"a\":1}\n\ndata: zeile1\ndata: zeile2\r\n\r\ndata:[DONE]\n\n";
        let soll = vec![
            Rahmen::Daten("{\"a\":1}".to_owned()),
            Rahmen::Daten("zeile1\nzeile2".to_owned()),
            Rahmen::Fertig,
        ];
        for breite in 1..=eingabe.len() {
            assert_eq!(rahmen_von(eingabe, breite), soll, "Breite {breite}");
        }
    }

    #[test]
    fn rahmen_ohne_leerzeile_und_aufrufnamen_sind_begrenzt() {
        // Viele data-Zeilen ohne Leerzeile (auch leere) sprengen die Grenze.
        let mut leser = SseLeser::neu();
        let zeile = format!("data: {}\n", "x".repeat(60_000));
        let mut fehler = None;
        for _ in 0..40 {
            if let Err(f) = leser.push(zeile.as_bytes()) {
                fehler = Some(f);
                break;
            }
        }
        assert_eq!(fehler, Some(StromFehler::Ungueltig("rahmen")));
        let mut leser = SseLeser::neu();
        let mut fehler = None;
        for _ in 0..(ZEILE_MAX + 10) {
            if let Err(f) = leser.push(b"data:\n") {
                fehler = Some(f);
                break;
            }
        }
        assert_eq!(fehler, Some(StromFehler::Ungueltig("rahmen")));
        // Mit Leerzeilen bleibt jeder Rahmen klein: kein Fehler.
        let mut leser = SseLeser::neu();
        for _ in 0..50 {
            leser.push(zeile.as_bytes()).unwrap();
            leser.push(b"\n").unwrap();
        }
        // id und name zaehlen mit.
        let mut a = Aggregat::neu(false);
        let gross = "n".repeat(900_000);
        let mut ende = Ok(None);
        for i in 0..20 {
            ende = a.rahmen(
                &json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":i,"id":gross,"function":{"name":gross}}]}}]})
                    .to_string(),
            );
            if ende.is_err() {
                break;
            }
        }
        assert_eq!(ende, Err(StromFehler::ZuGross));
    }

    #[test]
    fn leser_gibt_angefangenen_rahmen_am_ende_aus_und_lehnt_fehler_ab() {
        assert_eq!(
            rahmen_von("data: {\"x\":2}", 5),
            vec![Rahmen::Daten("{\"x\":2}".to_owned())]
        );
        let mut leser = SseLeser::neu();
        assert_eq!(
            leser.push(&vec![b'a'; ZEILE_MAX + 1]),
            Err(StromFehler::Ungueltig("zeile"))
        );
        let mut leser = SseLeser::neu();
        assert_eq!(
            leser.push(b"data: \xff\xfe\n\n"),
            Err(StromFehler::Ungueltig("utf8"))
        );
    }

    #[test]
    fn think_filter_gleicht_think_entfernen_bei_jeder_zerlegung() {
        let text = "Vor <think>innen</think> mitte <think>nochmal</think>Ende <th rest";
        let soll = "Vor  mitte Ende <th rest";
        for breite in 1..=text.len() {
            let mut f = ThinkFilter::neu();
            let mut aus = String::new();
            for stueck in text.as_bytes().chunks(breite) {
                // Nur an Zeichengrenzen zerlegen (ASCII-Text).
                aus.push_str(&f.push(std::str::from_utf8(stueck).expect("ascii")));
            }
            aus.push_str(&f.ende());
            assert_eq!(aus, soll, "Breite {breite}");
        }
        let mut f = ThinkFilter::neu();
        let mut aus = f.push("sichtbar <think>nie geschlossen");
        aus.push_str(&f.ende());
        assert_eq!(aus, "sichtbar ");
    }

    fn chunk(delta: &Value) -> String {
        json!({"id":"c1","model":"m","choices":[{"index":0,"delta":delta,"finish_reason":null}]})
            .to_string()
    }

    #[test]
    fn aggregat_baut_message_aus_text_reasoning_und_parallelen_aufrufen() {
        let mut a = Aggregat::neu(false);
        assert_eq!(
            a.rahmen(&chunk(&json!({"role":"assistant","content":""})))
                .unwrap(),
            None
        );
        assert!(!a.inhalt_gesehen());
        assert_eq!(
            a.rahmen(&chunk(&json!({"reasoning_content":"denke"})))
                .unwrap(),
            None
        );
        assert!(a.inhalt_gesehen());
        assert_eq!(
            a.rahmen(&chunk(&json!({"content":"Hal"}))).unwrap(),
            Some("Hal".to_owned())
        );
        assert_eq!(
            a.rahmen(&chunk(&json!({"content":"lo"}))).unwrap(),
            Some("lo".to_owned())
        );
        a.rahmen(&chunk(&json!({"tool_calls":[
            {"index":0,"id":"a","type":"function","function":{"name":"read_file","arguments":"{\"pa"}},
            {"index":1,"id":"b","type":"function","function":{"name":"search","arguments":""}}
        ]})))
        .unwrap();
        a.rahmen(&chunk(&json!({"tool_calls":[
            {"index":1,"function":{"arguments":"{\"q\":1}"}},
            {"index":0,"function":{"arguments":"th\":\"x\"}"}}
        ]})))
        .unwrap();
        a.rahmen(
            &json!({"id":"c1","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})
                .to_string(),
        )
        .unwrap();
        // Usage-Chunk mit leeren choices (include_usage).
        a.rahmen(&json!({"id":"c1","choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2,"cached_tokens":1}}).to_string())
            .unwrap();
        assert!(a.hat_ende() && a.hat_usage());
        let k = a.koerper();
        let m = &k["choices"][0]["message"];
        assert_eq!(m["content"], "Hallo");
        assert_eq!(m["reasoning_content"], "denke");
        assert_eq!(m["tool_calls"][0]["id"], "a");
        assert_eq!(m["tool_calls"][0]["function"]["name"], "read_file");
        assert_eq!(
            m["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"x\"}"
        );
        assert_eq!(m["tool_calls"][1]["function"]["arguments"], "{\"q\":1}");
        assert_eq!(k["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(k["usage"]["cached_tokens"], 1);
        assert_eq!(k["id"], "c1");
        assert_eq!(k["model"], "m");
    }

    #[test]
    fn aggregat_usage_in_choices_fehlende_usage_und_fehlerrahmen() {
        // Kimi liefert die Usage im choice.
        let mut a = Aggregat::neu(false);
        a.rahmen(
            &json!({"choices":[{"index":0,"delta":{"content":"x"},"finish_reason":"stop","usage":{"prompt_tokens":3}}]})
                .to_string(),
        )
        .unwrap();
        assert_eq!(a.koerper()["usage"]["prompt_tokens"], 3);
        // Ohne Usage fehlt das Feld (der Lauf schreibt unknown-Zaehler).
        let mut b = Aggregat::neu(false);
        b.rahmen(&chunk(&json!({"content":"y"}))).unwrap();
        assert!(b.koerper().get("usage").is_none());
        assert_eq!(b.koerper()["choices"][0]["message"]["content"], "y");
        // Fehlerrahmen und ungueltiges JSON.
        let mut c = Aggregat::neu(false);
        assert!(matches!(
            c.rahmen("{\"error\":{\"code\":\"x\",\"message\":\"m\"}}"),
            Err(StromFehler::Fehlerrahmen(_))
        ));
        assert_eq!(
            c.rahmen("{kaputt").unwrap_err(),
            StromFehler::Ungueltig("json")
        );
    }

    #[test]
    fn aggregat_deltas_ergeben_den_text_ohne_think() {
        let teile = ["Vor <th", "ink>ge", "heim</think>Na", "ch <", "b>"];
        let mut a = Aggregat::neu(true);
        let mut sichtbar = String::new();
        for teil in teile {
            if let Some(t) = a.rahmen(&chunk(&json!({"content":teil}))).unwrap() {
                sichtbar.push_str(&t);
            }
        }
        sichtbar.push_str(&a.text_ende());
        assert_eq!(sichtbar, "Vor Nach <b>");
        assert_eq!(a.text(), teile.concat());
    }
}
