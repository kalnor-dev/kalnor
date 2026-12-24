//! Lesende Archivpruefung, ohne Import oder Live-Abgleich.

use std::path::Path;

use crate::fehler::Fehler;
use crate::verbrauch_archiv::{lies_datei, pruefe};

pub(crate) fn ausfuehren(pfad: &Path, json: bool) -> Result<i32, Fehler> {
    let bytes = lies_datei(pfad).map_err(Fehler::Bedienung)?;
    let archiv = pruefe(&bytes).map_err(Fehler::Bedienung)?;
    let von = archiv.rows.iter().map(|z| &z.day).min();
    let bis = archiv.rows.iter().map(|z| &z.day).max();
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "scope": "archive_file",
                "live_comparison_performed": false,
                "source_rows": archiv.source_rows,
                "aggregate_rows": archiv.rows.len(),
                "from": von,
                "to": bis
            })
        );
    } else {
        println!(
            "Archive file valid: {} rows, {} daily aggregates. No live sync.",
            archiv.source_rows,
            archiv.rows.len()
        );
    }
    Ok(0)
}

#[cfg(windows)]
pub fn windows_ausfuehren(args: crate::cli::UsageArgs) -> Result<i32, Fehler> {
    use crate::cli::UsageBefehl;

    match args.befehl {
        UsageBefehl::Check(a) => ausfuehren(&a.datei, a.json),
        UsageBefehl::Import(_) | UsageBefehl::Archive(_) | UsageBefehl::Forget(_) => {
            Err(Fehler::Bedienung(
                "The protected persistent usage index is unavailable on Windows. \
                 usage check validates the archive file without importing."
                    .to_owned(),
            ))
        }
    }
}
