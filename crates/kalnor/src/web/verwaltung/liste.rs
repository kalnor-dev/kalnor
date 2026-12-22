//! Gemeinsame Gesprächsgrenzen für Laufliste, Verwaltungsaktionen und Fristablauf.
//! Das erste Kind setzt eine Zeile fort. Jedes spätere Geschwister beginnt eine eigene.
//! Bereits abgelegte Gruppen behalten die zum Zeitpunkt ihrer Ablage gewählten Läufe.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{Eintrag, Ergebnis, Fehl, LaufInfo, Meta, zeit_lesen};

pub(super) struct Knoten<'a> {
    pub(super) id: &'a str,
    pub(super) vorgaenger: Option<&'a str>,
    pub(super) kette: Option<&'a str>,
    pub(super) start: &'a str,
}

impl<'a> From<&'a LaufInfo> for Knoten<'a> {
    fn from(lauf: &'a LaufInfo) -> Self {
        Self {
            id: &lauf.id,
            vorgaenger: lauf.vorgaenger.as_deref(),
            kette: lauf.ketten_eltern.as_deref(),
            start: &lauf.start,
        }
    }
}

struct Baum<'a> {
    knoten: &'a [Knoten<'a>],
    index: HashMap<&'a str, usize>,
    kinder: HashMap<&'a str, Vec<usize>>,
    schritte: HashMap<&'a str, Vec<usize>>,
}

impl<'a> Baum<'a> {
    fn neu(knoten: &'a [Knoten<'a>]) -> Self {
        let mut baum = Self {
            knoten,
            index: HashMap::new(),
            kinder: HashMap::new(),
            schritte: HashMap::new(),
        };
        for (i, l) in knoten.iter().enumerate() {
            baum.index.insert(l.id, i);
            if let Some(kette) = l.kette {
                baum.schritte.entry(kette).or_default().push(i);
            } else if let Some(eltern) = l.vorgaenger {
                baum.kinder.entry(eltern).or_default().push(i);
            }
        }
        for kinder in baum.kinder.values_mut() {
            kinder.sort_unstable_by_key(|&i| (knoten[i].start, knoten[i].id));
        }
        baum
    }

    fn zeile(
        &self,
        wurzel: usize,
        belegt: &mut HashSet<usize>,
        kind: impl Fn(usize) -> Option<usize>,
    ) -> Eintrag {
        let mut laeufe = vec![wurzel];
        belegt.insert(wurzel);
        let mut von = wurzel;
        while let Some(k) = kind(von) {
            if !belegt.insert(k) {
                break;
            }
            laeufe.push(k);
            von = k;
        }
        Eintrag {
            wurzel: self.knoten[wurzel].id.to_owned(),
            laeufe,
        }
    }

    /// Prüft den gespeicherten Auswahlpfad gegen das Ledger, bevor eine Datei
    /// als Mitglied gilt. Eine Liste fremder IDs darf keine Löschziele benennen.
    fn gespeicherte_auswahl(
        &self,
        wurzel: usize,
        ids: &[String],
        stichtag: &str,
        meta: &BTreeMap<String, Meta>,
    ) -> Ergebnis<Vec<usize>> {
        let fehler = || Fehl::intern("Gesprächszuordnung im Papierkorb ist widersprüchlich");
        let bis = zeit_lesen(stichtag).ok_or_else(fehler)?;
        if ids.first().map(String::as_str) != Some(self.knoten[wurzel].id) {
            return Err(fehler());
        }
        let damals = |i: usize| zeit_lesen(self.knoten[i].start).is_some_and(|start| start <= bis);
        let mut gesehen = HashSet::new();
        let mut erwartet = self
            .zeile(wurzel, &mut gesehen, |i| {
                self.kinder
                    .get(self.knoten[i].id)?
                    .iter()
                    .copied()
                    .find(|&k| damals(k) && !meta.contains_key(self.knoten[k].id))
            })
            .laeufe;
        let schritte: Vec<_> = erwartet
            .iter()
            .flat_map(|&i| {
                self.schritte
                    .get(self.knoten[i].id)
                    .into_iter()
                    .flatten()
                    .copied()
            })
            .filter(|&i| damals(i) && gesehen.insert(i))
            .collect();
        erwartet.extend(schritte);
        let geliefert: HashSet<_> = ids.iter().map(String::as_str).collect();
        if geliefert.len() != ids.len()
            || erwartet.len() != ids.len()
            || !erwartet
                .iter()
                .all(|&i| geliefert.contains(self.knoten[i].id))
        {
            return Err(fehler());
        }
        Ok(erwartet)
    }

    /// Altdaten haben keine gespeicherten Mitglieder. Die frühere Verwaltungslogik
    /// startete bei Wurzeln, danach in Ledger-Reihenfolge (run_id) und nahm das jüngste Kind.
    /// Nur der damalige zusammenhängende Baum kann die Ablage beeinflusst haben.
    fn alter_eintrag(&self, wurzel: usize, stichtag: &str) -> Vec<usize> {
        let mut teilbaum = HashSet::new();
        let mut offen = vec![wurzel];
        while let Some(i) = offen.pop() {
            if !teilbaum.insert(i) {
                continue;
            }
            let l = &self.knoten[i];
            if let Some(p) = l.kette.or(l.vorgaenger).and_then(|id| self.index.get(id)) {
                offen.push(*p);
            }
            offen.extend(self.kinder.get(l.id).into_iter().flatten());
            offen.extend(self.schritte.get(l.id).into_iter().flatten());
        }
        let zeit = zeit_lesen(stichtag);
        teilbaum.retain(|&i| {
            zeit_lesen(self.knoten[i].start)
                .zip(zeit)
                .is_some_and(|(start, bis)| start <= bis)
        });
        let mut reihenfolge: Vec<_> = teilbaum.iter().copied().collect();
        reihenfolge.sort_unstable_by_key(|&i| {
            let l = &self.knoten[i];
            let folge = l.kette.is_some()
                || l.vorgaenger
                    .and_then(|id| self.index.get(id))
                    .is_some_and(|p| teilbaum.contains(p));
            (folge, l.id)
        });
        let mut belegt = HashSet::new();
        for i in reihenfolge {
            if belegt.contains(&i) {
                continue;
            }
            let mut zeile = self.zeile(i, &mut belegt, |von| {
                self.kinder
                    .get(self.knoten[von].id)?
                    .iter()
                    .rev()
                    .copied()
                    .find(|k| teilbaum.contains(k))
            });
            let schritte: Vec<_> = zeile
                .laeufe
                .iter()
                .flat_map(|&j| {
                    self.schritte
                        .get(self.knoten[j].id)
                        .into_iter()
                        .flatten()
                        .copied()
                })
                .filter(|s| teilbaum.contains(s) && belegt.insert(*s))
                .collect();
            zeile.laeufe.extend(schritte);
            if i == wurzel {
                return zeile.laeufe;
            }
        }
        // Fehlendes Datum oder nicht rekonstruierbare alte Zeile: nie Nachbarn einbeziehen.
        vec![wurzel]
    }
}

/// Jede Lauf-ID gehört genau einer Zeile. Mitglieder im Papierkorb sind für neue
/// Nachfolger gesperrt. Eigene Metadaten halten historische Seitenzweige adressierbar.
pub(super) fn gruppieren(
    knoten: &[Knoten<'_>],
    meta: &BTreeMap<String, Meta>,
) -> Ergebnis<Vec<Eintrag>> {
    let baum = Baum::neu(knoten);
    let mut belegt = HashSet::new();
    let mut zeilen = Vec::new();
    for (id, m) in meta {
        let Some(zeit) = m.trashed_at.as_deref().or(m.purged_at.as_deref()) else {
            continue;
        };
        let Some(&wurzel) = baum.index.get(id.as_str()) else {
            if m.members.is_some() {
                return Err(Fehl::intern(
                    "Gesprächswurzel im Papierkorb fehlt im Ledger",
                ));
            }
            continue;
        };
        let laeufe = match &m.members {
            Some(ids) => baum.gespeicherte_auswahl(wurzel, ids, zeit, meta)?,
            None => baum.alter_eintrag(wurzel, zeit),
        };
        if !laeufe.iter().all(|&i| belegt.insert(i)) {
            return Err(Fehl::intern("Gespräche im Papierkorb überlappen sich"));
        }
        zeilen.push(Eintrag {
            wurzel: id.clone(),
            laeufe,
        });
    }
    let nachfolger: HashMap<_, _> = baum
        .kinder
        .iter()
        .filter_map(|(&p, ks)| {
            if belegt.contains(baum.index.get(p)?) {
                return None;
            }
            ks.iter()
                .copied()
                .find(|&k| !belegt.contains(&k) && !meta.contains_key(knoten[k].id))
                .map(|k| (p, k))
        })
        .collect();
    let folgt: HashSet<_> = nachfolger.values().copied().collect();
    let mut reihenfolge: Vec<_> = (0..knoten.len()).collect();
    reihenfolge.sort_unstable_by_key(|&i| {
        let l = &knoten[i];
        (l.kette.is_some() || folgt.contains(&i), l.id)
    });
    for i in reihenfolge {
        if belegt.contains(&i) {
            continue;
        }
        let mut zeile = baum.zeile(i, &mut belegt, |von| {
            nachfolger.get(knoten[von].id).copied()
        });
        let schritte: Vec<_> = zeile
            .laeufe
            .iter()
            .flat_map(|&j| {
                baum.schritte
                    .get(knoten[j].id)
                    .into_iter()
                    .flatten()
                    .copied()
            })
            .filter(|s| belegt.insert(*s))
            .collect();
        zeile.laeufe.extend(schritte);
        zeilen.push(zeile);
    }
    Ok(zeilen)
}
