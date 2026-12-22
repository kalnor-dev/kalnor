//! Erzeugt freigegebene Wissensindizes aus an NTFS-Handles gebundenen Quellen.

use std::fs::File;
use std::io;
use std::path::Path;

use crate::env_sync::{
    MAX_KONFIG_BYTES, atomar_schreiben_modus, private_datei_lesen, privaten_ordner_pruefen,
    sync_sperre, vorfahren_pruefen,
};

use super::{
    IndexZiel, MAX_DATEI_BYTES, MAX_DATEIEN, MAX_SUCHE_BYTES, Quellen, SCOPES, index_titel,
    rendere_index_eintraege, sammle_notizen_windows, windows::Wurzel,
};

const INDEX_DATEI: &str = "INDEX.md";

type DateiId = (u64, u64);

struct Wissenswurzel<'a> {
    scope: &'a str,
    wurzel: Wurzel,
    id: DateiId,
    vorfahren: Vec<DateiId>,
    schreibbar: bool,
}

struct IndexPlan {
    ziel: IndexZiel,
    neu: Option<String>,
}

impl IndexPlan {
    fn veroeffentlichen(self) -> Result<IndexZiel, String> {
        if let Some(neu) = self.neu {
            // Ohne REPLACE_EXISTING bleibt eine zwischenzeitlich erstellte
            // oder an die Zielstelle umbenannte Datei unveraendert.
            atomar_schreiben_modus(&self.ziel.path, None, neu.as_bytes())
                .map_err(|e| format!("INDEX ({}) anlegen: {e}", self.ziel.scope))?;
        }
        Ok(self.ziel)
    }
}

pub(super) fn schreibe_index_dateien(quellen: &Quellen) -> Result<Vec<IndexZiel>, String> {
    if quellen.write_roots.is_empty() {
        return Err("INDEX-Generierung mangels Schreibfreigabe abgebrochen".to_owned());
    }
    if quellen.legacy && quellen.write_roots.len() != SCOPES.len() {
        return Err("INDEX-Generierung: Legacy-Checkout verlangt drei Schreibfreigaben".to_owned());
    }

    let _sperre = sync_sperre().map_err(|e| e.to_string())?;
    let mut wurzeln: Vec<Wissenswurzel<'_>> = Vec::new();
    for (scope, pfad) in &quellen.read_roots {
        let wurzel = Wurzel::schreibend_oeffnen(pfad)
            .map_err(|e| format!("INDEX-Wurzel {scope} nicht sicher oeffenbar: {e}"))?;
        let id = pfad_id(wurzel.ordner_handle()).map_err(|e| e.to_string())?;
        let vorfahren = wurzel
            .vorfahren()
            .iter()
            .map(pfad_id)
            .collect::<io::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        let schreibbar = quellen.write_roots.contains_key(scope);
        for alt in &wurzeln {
            if quellen.legacy && id != alt.id {
                return Err("Legacy-INDEX verlangt eine gemeinsame Wissenswurzel".to_owned());
            }
            if !quellen.legacy
                && (schreibbar || alt.schreibbar)
                && (id == alt.id || vorfahren.contains(&alt.id) || alt.vorfahren.contains(&id))
            {
                return Err(format!(
                    "Wissenswurzeln {scope} und {} ueberlappen",
                    alt.scope
                ));
            }
        }
        wurzeln.push(Wissenswurzel {
            scope,
            wurzel,
            id,
            vorfahren,
            schreibbar,
        });
    }

    let mut byte_budget = MAX_SUCHE_BYTES;
    let mut datei_budget = MAX_DATEIEN;
    let mut plaene = Vec::new();
    for quelle in wurzeln.iter().filter(|wurzel| wurzel.schreibbar) {
        let wurzel = &quelle.wurzel;
        let scope = quelle.scope;
        vorfahren_pruefen(wurzel).map_err(|e| e.to_string())?;
        privaten_ordner_pruefen(wurzel).map_err(|e| format!("INDEX-Zielordner {scope}: {e}"))?;
        let pfad = wurzel.pfad().join(INDEX_DATEI);
        let alter_index = private_datei_lesen(&pfad)
            .map_err(|e| format!("Vorhandener INDEX nicht sicher lesbar: {e}"))?;
        let scopes: &[&str] = if quellen.legacy {
            &SCOPES
        } else {
            std::slice::from_ref(&scope)
        };
        let (text, notes) = rendere(wurzel, scopes, &mut byte_budget, &mut datei_budget)?;
        if text.len() as u64 > MAX_KONFIG_BYTES {
            return Err("INDEX ueberschreitet 4 MiB".to_owned());
        }
        let scope = if quellen.legacy { "alle" } else { scope }.to_owned();
        let neu = match alter_index {
            Some(alt) if alt == text => None,
            Some(_) => {
                return Err(format!(
                    "INDEX ({scope}) weicht ab. Bestehende Datei bleibt erhalten."
                ));
            }
            None => Some(text),
        };
        plaene.push(IndexPlan {
            ziel: IndexZiel {
                path: pfad,
                scope,
                notes,
            },
            neu,
        });
        if quellen.legacy {
            break;
        }
    }

    plaene
        .into_iter()
        .map(IndexPlan::veroeffentlichen)
        .collect()
}

fn pfad_id(datei: &File) -> io::Result<DateiId> {
    let information = winx::winapi_util::file::information(datei)?;
    Ok((information.volume_serial_number(), information.file_index()))
}

fn rendere(
    wurzel: &Wurzel,
    scopes: &[&str],
    byte_budget: &mut usize,
    datei_budget: &mut usize,
) -> Result<(String, usize), String> {
    let mut notizen = Vec::new();
    for scope in scopes {
        let _scope_handle = match wurzel.oeffne_ordner(Path::new(scope)) {
            Ok(ordner) => ordner,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("INDEX-Scope {scope} nicht sicher lesbar: {e}")),
        };
        let namen = sammle_notizen_windows(wurzel, scope)?;
        *datei_budget = datei_budget
            .checked_sub(namen.len())
            .ok_or("zu viele Notizen fuer INDEX")?;
        notizen.extend(namen);
    }
    rendere_index_eintraege(notizen.into_iter().map(|rel| {
        let roh = wurzel
            .lies(Path::new(&rel), MAX_DATEI_BYTES)
            .map_err(|e| format!("INDEX-Notiz nicht sicher lesbar: {e}"))?
            .ok_or("INDEX-Notiz ueberschreitet 1 MiB")?;
        let text = String::from_utf8_lossy(&roh);
        *byte_budget = byte_budget
            .checked_sub(text.len())
            .ok_or("INDEX-Notizen ueberschreiten insgesamt 32 MiB")?;
        let titel = index_titel(&rel, &text);
        Ok((rel, titel))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn erstanlage_ersetzt_keine_waehrend_der_planung_eingetauschte_datei() {
        let t = tempfile::tempdir().unwrap();
        let sid = win_custody::current_user_sid_string().unwrap();
        win_custody::SecurityDescriptor::from_sddl(&format!(
            "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        ))
        .unwrap()
        .apply_to_tree(t.path(), true)
        .unwrap();
        let pfad = t.path().join(INDEX_DATEI);
        assert_eq!(private_datei_lesen(&pfad).unwrap(), None);
        let plan = IndexPlan {
            ziel: IndexZiel {
                path: pfad.clone(),
                scope: "public".to_owned(),
                notes: 1,
            },
            neu: Some("Geplanter Index".to_owned()),
        };
        let andere_datei = t.path().join("anderer-inhalt.md");
        fs::write(&andere_datei, b"Konkurrierender synthetischer Bestand").unwrap();
        fs::rename(andere_datei, &pfad).unwrap();
        let err = plan.veroeffentlichen().err().unwrap();
        assert!(err.contains("veroeffentlichen"));
        assert_eq!(
            fs::read(pfad).unwrap(),
            b"Konkurrierender synthetischer Bestand"
        );
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
    }
}
