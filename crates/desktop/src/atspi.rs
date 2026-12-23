//! Echte AT-SPI-Anbindung ueber zbus (kein eigenes atspi-Crate): Adresse des
//! Barrierefreiheits-Busses vom Session-Bus (`org.a11y.Bus`), Registry-Wurzel,
//! Accessible-, Action-, Text-, EditableText- und Value-Schnittstellen.
//!
//! Der Zugriff ist an genau eine App gebunden (Bus-Name, ueber die PID mit den
//! KWin-Fenstern der App-ID abgeglichen). Kinder anderer Bus-Namen werden nie
//! verfolgt; Passwortfelder werden nie gelesen. Jeder Aufruf hat eine Frist.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use zbus::Connection;
use zbus::OwnedObjectPath;
use zbus::proxy::{Builder, CacheProperties, Proxy};

use crate::a11y::{App, Grenzen, Knoten, MAX_KINDER, MAX_TEXT, ist_gesperrter_knoten};
use crate::fehler::{Ergebnis, fehler};
use crate::fenster::Fenster;

const FRIST: Duration = Duration::from_secs(2);
/// Gesamtfrist fuer einen Baumabruf; danach kommt, was bis dahin gelesen war.
const BAUM_FRIST: Duration = Duration::from_secs(8);
const REGISTRY: &str = "org.a11y.atspi.Registry";
const WURZEL: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const ACTION: &str = "org.a11y.atspi.Action";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const VALUE: &str = "org.a11y.atspi.Value";

/// Namen der AT-SPI-Zustandsbits (Index = Bit).
const ZUSTAENDE: &[&str] = &[
    "invalid",
    "active",
    "armed",
    "busy",
    "checked",
    "collapsed",
    "defunct",
    "editable",
    "enabled",
    "expandable",
    "expanded",
    "focusable",
    "focused",
    "has-tooltip",
    "horizontal",
    "iconified",
    "modal",
    "multi-line",
    "multiselectable",
    "opaque",
    "pressed",
    "resizable",
    "selectable",
    "selected",
    "sensitive",
    "showing",
    "single-line",
    "stale",
    "transient",
    "vertical",
    "visible",
    "manages-descendants",
    "indeterminate",
    "required",
    "truncated",
    "animated",
    "invalid-entry",
    "supports-autocompletion",
    "selectable-text",
    "is-default",
    "visited",
    "checkable",
    "has-popup",
    "read-only",
];

/// Zustaende, die das Modell braucht (der Rest bleibt weg: kuerzer).
const ZUSTAENDE_ZEIGEN: &[&str] = &[
    "checked",
    "expanded",
    "collapsed",
    "focused",
    "pressed",
    "selected",
    "editable",
    "read-only",
    "checkable",
    "indeterminate",
    "required",
];

/// AT-SPI-Client fuer den Hintergrund-Weg unter Linux (gebunden an genau einen Bus-Namen).
pub struct Atspi {
    bus: Connection,
    /// Eindeutiger Bus-Name der gebundenen App.
    gebunden: Option<String>,
}

fn zf(was: &str, e: impl std::fmt::Display) -> crate::fehler::Fehler {
    fehler(format!("AT-SPI {was}: {e}"))
}

impl Atspi {
    /// Verbindet mit dem Barrierefreiheits-Bus (Adresse vom Session-Bus).
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn der Session-Bus oder `org.a11y.Bus` nicht
    /// erreichbar ist, die Frist ablaeuft oder die Bus-Adresse ungueltig ist.
    pub async fn verbinden() -> Ergebnis<Self> {
        let sitzung = Connection::session()
            .await
            .map_err(|e| zf("Session-Bus", e))?;
        let adresse: String = tokio::time::timeout(FRIST, async {
            let p = Proxy::new(&sitzung, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
                .await
                .map_err(|e| zf("org.a11y.Bus", e))?;
            p.call("GetAddress", &())
                .await
                .map_err(|e| zf("GetAddress", e))
        })
        .await
        .map_err(|_| fehler("AT-SPI: org.a11y.Bus antwortet nicht"))??;
        let bus = zbus::connection::Builder::address(adresse.as_str())
            .build()
            .await
            .map_err(|e| zf("Bus", e))?;
        Ok(Self {
            bus,
            gebunden: None,
        })
    }

    async fn proxy(&self, ziel: &str, pfad: &str, schnittstelle: &str) -> Ergebnis<Proxy<'static>> {
        Builder::new(&self.bus)
            .destination(ziel.to_owned())
            .path(pfad.to_owned())
            .interface(schnittstelle.to_owned())
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(|e| zf("Proxy", e))
    }

    fn ziel(&self) -> Ergebnis<String> {
        self.gebunden
            .clone()
            .ok_or_else(|| fehler("keine App am Barrierefreiheits-Bus gebunden"))
    }

    /// Findet die App am Bus: PID eines KWin-Fensters der App-ID gleich der PID
    /// des Bus-Namens. Genau ein Treffer, sonst Fehler.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn kein Fenster mit PID vorliegt, die Registry nicht
    /// antwortet oder null bzw. mehrere AT-SPI-Eintraege zur App-ID passen.
    pub async fn binden(&mut self, app_id: &str, fenster: &[Fenster]) -> Ergebnis<App> {
        let pids: BTreeSet<u32> = fenster
            .iter()
            .filter(|f| f.hat_app_id(app_id) && f.pid != 0)
            .map(|f| f.pid)
            .collect();
        if pids.is_empty() {
            return Err(fehler(format!(
                "kein Fenster der App '{app_id}' mit Prozesskennung gefunden"
            )));
        }
        let wurzel = self.proxy(REGISTRY, WURZEL, ACCESSIBLE).await?;
        let apps: Vec<(String, OwnedObjectPath)> =
            tokio::time::timeout(FRIST, wurzel.call("GetChildren", &()))
                .await
                .map_err(|_| fehler("AT-SPI: Registry antwortet nicht"))?
                .map_err(|e| zf("Registry", e))?;
        let dbus = Proxy::new(
            &self.bus,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .await
        .map_err(|e| zf("DBus", e))?;
        let mut treffer: Vec<(String, String, u32)> = Vec::new();
        for (bus, pfad) in apps {
            let pid: Option<u32> = tokio::time::timeout(
                FRIST,
                dbus.call("GetConnectionUnixProcessID", &(bus.as_str(),)),
            )
            .await
            .ok()
            .and_then(Result::ok);
            let Some(pid) = pid else { continue };
            if pids.contains(&pid) {
                treffer.push((bus, pfad.to_string(), pid));
            }
        }
        let (bus, pfad, pid) = match treffer.as_slice() {
            [] => {
                return Err(fehler(format!(
                    "App '{app_id}' ist nicht am Barrierefreiheits-Bus (AT-SPI aus oder App \
                     ohne Unterstuetzung; Qt-Apps nach dem Einschalten neu starten oder mit \
                     QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1 starten)"
                )));
            }
            [eins] => eins.clone(),
            _ => {
                return Err(fehler(format!(
                    "mehrere AT-SPI-Eintraege fuer '{app_id}': Bindung nicht eindeutig"
                )));
            }
        };
        let name: String = self
            .proxy(&bus, &pfad, ACCESSIBLE)
            .await?
            .get_property("Name")
            .await
            .unwrap_or_default();
        self.gebunden = Some(bus);
        Ok(App {
            name: crate::a11y::bereinigt(&name, 80),
            pid,
        })
    }

    /// Loest die Bindung an die aktuelle App.
    pub fn loesen(&mut self) {
        self.gebunden = None;
    }

    /// Ein Knoten (ohne Kinder) oder, mit `tiefe > 0`, ein Teilbaum.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn keine App gebunden ist oder der Wurzelknoten
    /// nicht ueber AT-SPI gelesen werden kann.
    pub async fn baum(&mut self, wurzel: Option<&str>, g: Grenzen) -> Ergebnis<Knoten> {
        let bus = self.ziel()?;
        let pfad = wurzel.unwrap_or(WURZEL).to_owned();
        let mut budget = g.knoten;
        let ende = Instant::now() + BAUM_FRIST;
        lesen(self, &bus, &pfad, g.tiefe, &mut budget, ende, true)
            .await
            .map(|(k, _)| k)
    }

    /// Liest einen einzelnen Knoten ohne Kinder.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn keine App gebunden ist oder der Knoten nicht
    /// gelesen werden kann.
    pub async fn knoten(&mut self, id: &str) -> Ergebnis<Knoten> {
        let bus = self.ziel()?;
        let mut budget = 1;
        let ende = Instant::now() + FRIST * 4;
        lesen(self, &bus, id, 0, &mut budget, ende, true)
            .await
            .map(|(k, _)| k)
    }

    /// Fuehrt die Aktion mit `index` ueber `org.a11y.atspi.Action::DoAction` aus.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn keine App gebunden ist, `index` nicht in `i32`
    /// passt oder der DBus-Aufruf fehlschlaegt bzw. die Frist ueberschreitet.
    pub async fn aktion(&mut self, id: &str, index: usize) -> Ergebnis<bool> {
        let bus = self.ziel()?;
        let p = self.proxy(&bus, id, ACTION).await?;
        let i = i32::try_from(index).map_err(|_| fehler("Aktionsindex"))?;
        tokio::time::timeout(FRIST, p.call("DoAction", &(i,)))
            .await
            .map_err(|_| fehler("AT-SPI: DoAction antwortet nicht"))?
            .map_err(|e| zf("DoAction", e))
    }

    /// Setzt den Textinhalt ueber `org.a11y.atspi.EditableText::SetTextContents`.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn keine App gebunden ist oder der DBus-Aufruf
    /// fehlschlaegt bzw. die Frist ueberschreitet.
    pub async fn text_setzen(&mut self, id: &str, text: &str) -> Ergebnis<bool> {
        let bus = self.ziel()?;
        let p = self.proxy(&bus, id, EDITABLE).await?;
        tokio::time::timeout(FRIST, p.call("SetTextContents", &(text,)))
            .await
            .map_err(|_| fehler("AT-SPI: SetTextContents antwortet nicht"))?
            .map_err(|e| zf("SetTextContents", e))
    }

    /// Setzt `CurrentValue` ueber `org.a11y.atspi.Value`.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn keine App gebunden ist oder der DBus-Aufruf
    /// fehlschlaegt bzw. die Frist ueberschreitet.
    pub async fn wert_setzen(&mut self, id: &str, wert: f64) -> Ergebnis<()> {
        let bus = self.ziel()?;
        let p = self.proxy(&bus, id, VALUE).await?;
        tokio::time::timeout(FRIST, p.set_property("CurrentValue", wert))
            .await
            .map_err(|_| fehler("AT-SPI: Value antwortet nicht"))?
            .map_err(|e| zf("CurrentValue", e))
    }
}

fn zustandsnamen(bits: &[u32]) -> Vec<&'static str> {
    let mut aus = Vec::new();
    for (i, n) in ZUSTAENDE.iter().enumerate() {
        let wort = bits.get(i / 32).copied().unwrap_or(0);
        if wort & (1 << (i % 32)) != 0 {
            aus.push(*n);
        }
    }
    aus
}

/// Ergebnis des Lesens: Knoten und ob er sichtbar (`showing`) ist.
type Gelesen = Ergebnis<(Knoten, bool)>;

/// Liest einen Knoten und bis `tiefe` Ebenen darunter. Nicht sichtbare Kinder
/// (ohne `showing`) werden nicht aufgenommen und nicht betreten.
fn lesen<'a>(
    a: &'a Atspi,
    bus: &'a str,
    pfad: &'a str,
    tiefe: usize,
    budget: &'a mut usize,
    ende: Instant,
    wurzel: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Gelesen> + Send + 'a>> {
    Box::pin(async move {
        let acc = a.proxy(bus, pfad, ACCESSIBLE).await?;
        let name: String = tokio::time::timeout(FRIST, acc.get_property("Name"))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let rolle_nr: u32 = tokio::time::timeout(FRIST, acc.call("GetRole", &()))
            .await
            .map_err(|_| fehler("AT-SPI: GetRole antwortet nicht"))?
            .map_err(|e| zf("GetRole", e))?;
        let rolle: String = tokio::time::timeout(FRIST, acc.call("GetRoleName", &()))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let bits: Vec<u32> = tokio::time::timeout(FRIST, acc.call("GetState", &()))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let alle = zustandsnamen(&bits);
        let schnittstellen: Vec<String> =
            tokio::time::timeout(FRIST, acc.call("GetInterfaces", &()))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
        let hat = |s: &str| schnittstellen.iter().any(|x| x == s);
        let geheim = ist_gesperrter_knoten(rolle_nr, &rolle, &name);
        let mut k = Knoten {
            id: pfad.to_owned(),
            rolle_nr,
            rolle,
            name,
            zustaende: alle
                .iter()
                .filter(|z| ZUSTAENDE_ZEIGEN.contains(z))
                .map(|z| (*z).to_owned())
                .collect(),
            bearbeitbar: hat(EDITABLE) && !geheim,
            ..Knoten::default()
        };
        if !alle.contains(&"enabled") && !alle.contains(&"sensitive") {
            k.zustaende.push("disabled".to_owned());
        }
        if !geheim && hat(ACTION) {
            let p = a.proxy(bus, pfad, ACTION).await?;
            let l: Vec<(String, String, String)> =
                tokio::time::timeout(FRIST, p.call("GetActions", &()))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
            k.aktionen = l.into_iter().map(|(n, _, _)| n).collect();
        }
        if !geheim {
            lese_knoten_wert(a, bus, pfad, &hat, &mut k).await?;
        }
        let sichtbar = wurzel || alle.contains(&"showing");
        if !geheim && tiefe > 0 && sichtbar && Instant::now() < ende {
            let kinder: Vec<(String, OwnedObjectPath)> =
                tokio::time::timeout(FRIST, acc.call("GetChildren", &()))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
            for (kbus, kpfad) in kinder.into_iter().take(MAX_KINDER) {
                if *budget == 0 || Instant::now() >= ende {
                    break;
                }
                // Nie aus der gebundenen App heraus.
                if kbus != bus {
                    continue;
                }
                *budget -= 1;
                let Ok((kind, zeigt)) =
                    lesen(a, bus, kpfad.as_str(), tiefe - 1, budget, ende, false).await
                else {
                    continue;
                };
                if !zeigt {
                    continue;
                }
                k.kinder.push(kind);
            }
        }
        Ok((k, alle.contains(&"showing")))
    })
}

async fn lese_knoten_wert(
    a: &Atspi,
    bus: &str,
    pfad: &str,
    hat: &impl Fn(&str) -> bool,
    k: &mut Knoten,
) -> Ergebnis<()> {
    if hat(TEXT) {
        let p = a.proxy(bus, pfad, TEXT).await?;
        let n: i32 = tokio::time::timeout(FRIST, p.get_property("CharacterCount"))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(0);
        if n > 0 {
            let bis = n.min(i32::try_from(MAX_TEXT).unwrap_or(200));
            let t: Option<String> = tokio::time::timeout(FRIST, p.call("GetText", &(0i32, bis)))
                .await
                .ok()
                .and_then(Result::ok);
            k.wert = t.filter(|t| !t.is_empty());
        }
    }
    if k.wert.is_none() && hat(VALUE) {
        let p = a.proxy(bus, pfad, VALUE).await?;
        let w: Option<f64> = tokio::time::timeout(FRIST, p.get_property("CurrentValue"))
            .await
            .ok()
            .and_then(Result::ok);
        k.wert = w.map(|w| w.to_string());
        k.wert_setzbar = w.is_some();
    } else if hat(VALUE) {
        k.wert_setzbar = true;
    }
    Ok(())
}
