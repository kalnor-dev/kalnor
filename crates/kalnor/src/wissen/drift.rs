//! Strictly read-only deterministic drift check (`kalnor knowledge drift-check`).
//!
//! Reports notes approaching or past `stale_after`, open drafts, open conflict
//! markers, and optional `tracks:` discrepancies against configured local
//! checkouts in `sources.json:tracks_repos`. Never writes to the vault or Git.

use std::path::Path;
use std::process::Command;

use serde::Serialize;
use time::{Date, Duration, Month, OffsetDateTime};

use super::frontmatter::{iso_datum_gueltig, parse_tracks};
use super::{
    MAX_DATEI_BYTES, Quellen, SCOPES, ist_archiv_pfad, lese_regulaer_begrenzt, offene_konflikte,
    parse_frontmatter, sammle_aus_quellen,
};

/// Note whose `stale_after` date is within the configured horizon or already past.
#[derive(Debug, Serialize)]
pub struct StaleItem {
    /// Relative note ID (`<scope>/.../<file>.md`).
    pub id: String,
    /// Frontmatter title (or path fallback).
    pub title: String,
    /// Frontmatter status.
    pub status: String,
    /// Configured `stale_after` ISO date.
    pub stale_after: String,
    /// Signed days remaining until `stale_after` (negative means overdue).
    pub days_remaining: i64,
}

/// Live note still in `status: draft`.
#[derive(Debug, Serialize)]
pub struct DraftItem {
    /// Relative note ID.
    pub id: String,
    /// Frontmatter title.
    pub title: String,
    /// Last `updated` date from frontmatter.
    pub updated: String,
}

/// Live note containing open conflict markers.
#[derive(Debug, Serialize)]
pub struct ConflictItem {
    /// Relative note ID.
    pub id: String,
    /// Frontmatter title.
    pub title: String,
    /// Number of open conflict blocks detected.
    pub count: usize,
}

/// Drift finding between a note's `tracks:` entry and a local checkout.
#[derive(Debug, Serialize)]
pub struct TrackDriftItem {
    /// Relative note ID.
    pub id: String,
    /// Raw `tracks:` entry string.
    pub track: String,
    /// Entry kind (`repo`, `compose`, or `file`).
    pub kind: String,
    /// Short machine-readable reason (`version_mismatch`, `commit_newer`, `missing_file`).
    pub reason: &'static str,
    /// Value recorded in the note (version or `updated` date).
    pub documented: String,
    /// Value observed in the local checkout.
    pub actual: String,
}

/// Aggregate counts for [`DriftReport`].
#[derive(Debug, Serialize)]
pub struct DriftSummary {
    /// Count of notes stale or expiring within the horizon.
    pub stale_soon: usize,
    /// Count of open draft notes.
    pub open_drafts: usize,
    /// Count of notes with open conflict markers.
    pub open_conflicts: usize,
    /// Count of `tracks:` drift findings.
    pub tracked_drift: usize,
    /// Total findings across all categories.
    pub total_findings: usize,
}

/// Read-only drift report returned by [`run_drift_check`].
#[derive(Debug, Serialize)]
pub struct DriftReport {
    /// UTC date (`YYYY-MM-DD`) on which the check ran.
    pub checked_at: String,
    /// Horizon in days used for `stale_after` checks.
    pub stale_horizon_days: u32,
    /// Number of live (non-archived, non-deprecated) notes scanned.
    pub notes_scanned: usize,
    /// Notes expiring soon or already overdue.
    pub stale_soon: Vec<StaleItem>,
    /// Live draft notes.
    pub open_drafts: Vec<DraftItem>,
    /// Live notes with open conflict blocks.
    pub open_conflicts: Vec<ConflictItem>,
    /// Drift detected against local checkouts referenced by `tracks:`.
    pub tracked_drift: Vec<TrackDriftItem>,
    /// Summary counters.
    pub summary: DriftSummary,
}

fn parse_iso_date(text: &str) -> Option<Date> {
    if !iso_datum_gueltig(text) {
        return None;
    }
    let parts: Vec<&str> = text.split('-').collect();
    let year: i32 = parts.first()?.parse().ok()?;
    let month: u8 = parts.get(1)?.parse().ok()?;
    let day: u8 = parts.get(2)?.parse().ok()?;
    Date::from_calendar_date(year, Month::try_from(month).ok()?, day).ok()
}

fn format_iso_date(date: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        date.month() as u8,
        date.day()
    )
}

fn read_git_last_date(repo: &Path, rel_path: Option<&str>) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo).args(["log", "-1", "--format=%cs"]);
    if let Some(rel) = rel_path {
        cmd.arg("--").arg(rel);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    iso_datum_gueltig(&text).then_some(text)
}

fn check_single_track(
    note_id: &str,
    note_updated: &str,
    track: &str,
    quellen: &Quellen,
) -> Vec<TrackDriftItem> {
    let Some((kind, rest)) = track.split_once(':') else {
        return Vec::new();
    };
    let kind = kind.trim();
    let rest = rest.trim();
    if rest.is_empty() || !matches!(kind, "repo" | "compose" | "file") {
        return Vec::new();
    }

    let (target_part, expected_version) = match rest.split_once('@') {
        Some((name, ver)) => (name.trim(), Some(ver.trim()).filter(|v| !v.is_empty())),
        None => (rest, None),
    };
    let (repo_name, rel_file) = match kind {
        "file" => match target_part.split_once(':') {
            Some((r, f)) if !r.trim().is_empty() && !f.trim().is_empty() => {
                (r.trim(), Some(f.trim()))
            }
            _ => return Vec::new(),
        },
        _ => (target_part, None),
    };

    let Some(checkout) = quellen.tracks_repos.get(repo_name) else {
        return Vec::new();
    };
    if !checkout.is_dir() {
        return Vec::new();
    }

    let mut items = Vec::new();
    if let Some(rel) = rel_file
        && !checkout.join(rel).exists()
    {
        items.push(TrackDriftItem {
            id: note_id.to_owned(),
            track: track.to_owned(),
            kind: kind.to_owned(),
            reason: "missing_file",
            documented: rel.to_owned(),
            actual: "missing".to_owned(),
        });
        return items;
    }

    if let Some(expected) = expected_version
        && let Ok(Some(ver_raw)) = lese_regulaer_begrenzt(&checkout.join("VERSION"), 4096)
    {
        let actual = ver_raw.trim().to_owned();
        if !actual.is_empty() && actual != expected {
            items.push(TrackDriftItem {
                id: note_id.to_owned(),
                track: track.to_owned(),
                kind: kind.to_owned(),
                reason: "version_mismatch",
                documented: expected.to_owned(),
                actual,
            });
        }
    }

    if iso_datum_gueltig(note_updated)
        && let Some(last_commit) = read_git_last_date(checkout, rel_file)
        && last_commit.as_str() > note_updated
    {
        items.push(TrackDriftItem {
            id: note_id.to_owned(),
            track: track.to_owned(),
            kind: kind.to_owned(),
            reason: "commit_newer",
            documented: note_updated.to_owned(),
            actual: last_commit,
        });
    }
    items
}

/// Run the read-only drift check across authorized notes using `today` as reference.
///
/// Vaults without `tracks:` entries produce zero `tracked_drift` findings.
///
/// # Errors
///
/// Returns `Err` if `scope_filter` is invalid or the note tree cannot be read.
pub fn run_drift_check_at(
    quellen: &Quellen,
    stale_days: u32,
    scope_filter: Option<&str>,
    today: Date,
) -> Result<DriftReport, String> {
    if let Some(scope) = scope_filter
        && !SCOPES.contains(&scope)
    {
        return Err(format!("Unknown scope: {scope}"));
    }
    #[cfg(not(windows))]
    let mut notes = sammle_aus_quellen(quellen, false)?;
    #[cfg(windows)]
    let notes: Vec<(String, std::path::PathBuf)> = Vec::new();
    if let Some(scope) = scope_filter {
        let prefix = format!("{scope}/");
        notes.retain(|(rel, _)| rel.starts_with(&prefix));
    }

    let horizon = today + Duration::days(i64::from(stale_days));
    let mut report = DriftReport {
        checked_at: format_iso_date(today),
        stale_horizon_days: stale_days,
        notes_scanned: 0,
        stale_soon: Vec::new(),
        open_drafts: Vec::new(),
        open_conflicts: Vec::new(),
        tracked_drift: Vec::new(),
        summary: DriftSummary {
            stale_soon: 0,
            open_drafts: 0,
            open_conflicts: 0,
            tracked_drift: 0,
            total_findings: 0,
        },
    };

    for (rel, path) in notes {
        if ist_archiv_pfad(&rel) {
            continue;
        }
        let Ok(Some(text)) = lese_regulaer_begrenzt(&path, MAX_DATEI_BYTES) else {
            continue;
        };
        let fm = parse_frontmatter(&text);
        let status = fm.get("status").map(String::as_str).unwrap_or("");
        if status == "deprecated" {
            continue;
        }
        report.notes_scanned += 1;

        let title = fm
            .get("title")
            .filter(|t| !t.is_empty())
            .cloned()
            .unwrap_or_else(|| rel.clone());
        let updated = fm.get("updated").cloned().unwrap_or_default();

        if let Some(sa) = fm.get("stale_after").and_then(|s| parse_iso_date(s))
            && sa <= horizon
        {
            report.stale_soon.push(StaleItem {
                id: rel.clone(),
                title: title.clone(),
                status: status.to_owned(),
                stale_after: format_iso_date(sa),
                days_remaining: (sa - today).whole_days(),
            });
        }
        if status == "draft" {
            report.open_drafts.push(DraftItem {
                id: rel.clone(),
                title: title.clone(),
                updated: updated.clone(),
            });
        }
        let conflicts = offene_konflikte(&text);
        if conflicts > 0 {
            report.open_conflicts.push(ConflictItem {
                id: rel.clone(),
                title: title.clone(),
                count: conflicts,
            });
        }
        for track in parse_tracks(&text) {
            report
                .tracked_drift
                .extend(check_single_track(&rel, &updated, &track, quellen));
        }
    }

    report.summary = DriftSummary {
        stale_soon: report.stale_soon.len(),
        open_drafts: report.open_drafts.len(),
        open_conflicts: report.open_conflicts.len(),
        tracked_drift: report.tracked_drift.len(),
        total_findings: report.stale_soon.len()
            + report.open_drafts.len()
            + report.open_conflicts.len()
            + report.tracked_drift.len(),
    };
    Ok(report)
}

/// Run the read-only drift check using the current UTC date.
///
/// # Errors
///
/// Returns `Err` if `scope_filter` is invalid or the note tree cannot be read.
pub fn run_drift_check(
    quellen: &Quellen,
    stale_days: u32,
    scope_filter: Option<&str>,
) -> Result<DriftReport, String> {
    let today = OffsetDateTime::now_utc().date();
    run_drift_check_at(quellen, stale_days, scope_filter, today)
}

/// Format a [`DriftReport`] as human-readable English plain text.
#[must_use]
pub fn format_drift_report(report: &DriftReport) -> String {
    let mut out = format!(
        "# Knowledge Drift Check ({}, {} notes, horizon {} days)\n\n",
        report.checked_at, report.notes_scanned, report.stale_horizon_days
    );
    out.push_str(&format!("## Stale soon: {}\n", report.stale_soon.len()));
    for item in &report.stale_soon {
        out.push_str(&format!(
            "- {} (stale_after {}, {} days)\n",
            item.id, item.stale_after, item.days_remaining
        ));
    }
    out.push_str(&format!("\n## Open drafts: {}\n", report.open_drafts.len()));
    for item in &report.open_drafts {
        out.push_str(&format!("- {} (updated {})\n", item.id, item.updated));
    }
    out.push_str(&format!(
        "\n## Open conflicts: {}\n",
        report.open_conflicts.len()
    ));
    for item in &report.open_conflicts {
        out.push_str(&format!("- {} ({})\n", item.id, item.count));
    }
    out.push_str(&format!(
        "\n## Tracked drift: {}\n",
        report.tracked_drift.len()
    ));
    for item in &report.tracked_drift {
        out.push_str(&format!(
            "- {} [{}] {}: documented '{}', actual '{}'\n",
            item.id, item.track, item.reason, item.documented, item.actual
        ));
    }
    out.push_str(&format!(
        "\nTotal findings: {}\n",
        report.summary.total_findings
    ));
    out
}
