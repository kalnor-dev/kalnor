//! Auftragsketten (siehe `docs/auftragsketten-spec.md`).
//!
//! R21a: Bausteine (Schrittfreigabe, Kettenreservierung, Pruef-Executor,
//! Stand-Identitaet, Pfadregel, Plan-Host-Validator, Review-Vertrag, Rollenbelegung).
//! R21b: Ketten-Supervisor (`supervisor`, `schritt`, `prompts`), `kalnor chain`
//! (`befehl`), Anzeige (`anzeige`) und Recovery (`wiederherstellung`).

pub mod anzeige;
pub mod auswertung;
pub mod befehl;
pub mod dateien;
pub mod diffblock;
pub mod freigabe;
pub mod pfadregel;
pub mod plan;
pub mod prompts;
pub mod pruefung;
pub mod reservierung;
pub mod review;
pub mod rollen;
pub mod router;
pub mod router_kontext;
pub mod schritt;
pub mod stand;
pub mod supervisor;
pub mod wellen;
pub mod wiederherstellung;
