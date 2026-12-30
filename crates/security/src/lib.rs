//! Central secret filter for everything Kalnor persists or displays.
//!
//! Important: the filter only applies to persistence (ledger, raw stream) and
//! display (web). What goes to the model (model history, tool results returned
//! to the loop) and what is stored in project files (working copy, diffs,
//! hashes) remains unchanged, otherwise work would break.
//!
//! Two sources are redacted:
//! 1. Values of known environment key variables, verbatim
//!    (`[geschwärzt:NAME]`);
//! 2. common patterns (API key prefixes, PEM private keys,
//!    Bearer tokens, `NAME=value` assignments with secret names).
//!
//! The MCP client uses the same core functions (`schwaerzen`,
//! `schwaerzen_wert`) for its server secrets.
pub mod crypto;
pub mod env_codec;
pub mod fs_atomic;
pub mod net;

use serde_json::Value;

/// Minimum length of an explicit value to be redacted.
pub const SCHWAERZEN_MIN: usize = 8;
/// Minimum length of an environment value (shorter values are too generic).
pub const UMGEBUNG_MIN: usize = 12;

/// Minimum length of an active run's key (explicit variable/value pair);
/// shorter than [`UMGEBUNG_MIN`] because short LAN and proxy keys occur.
pub const AKTIV_MIN: usize = 6;

/// Key of the active run (process-global), see [`aktiven_schluessel_merken`].
static AKTIV: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// Records the active run's key as a (variable, value) pair: starting at
/// [`AKTIV_MIN`] characters it is redacted in `filtern`, `filtern_wert`, and
/// [`StromFilter`], even when the environment rule (too short) skips it.
pub fn aktiven_schluessel_merken(name: &str, wert: &str) {
    if wert.chars().count() < AKTIV_MIN {
        return;
    }
    if let Ok(mut liste) = AKTIV.lock()
        && !liste.iter().any(|(n, w)| n == name && w == wert)
    {
        liste.push((name.to_owned(), wert.to_owned()));
    }
}

/// Registers a configured secret (at least [`AKTIV_MIN`] characters) in the
/// process filter so `kalnor web` and other display paths also reliably redact
/// custom tokens without a standard prefix.
pub fn registriere_geheimnis(name: &str, wert: &str) {
    aktiven_schluessel_merken(name, wert);
}

/// Active values have already passed their own minimum length check. Sort all
/// matches together so a short active value does not redact only the middle of
/// a longer environment value.
fn alle_werte(text: &str, geheim: &[(String, String)]) -> String {
    let aktiv = AKTIV.lock().ok();
    werte_ersetzen(text, geheim, aktiv.as_deref().map_or(&[], Vec::as_slice))
}

/// Key variable names that are always redacted.
const BEKANNTE_NAMEN: &[&str] = &[
    "DEEPSEEK_API_KEY",
    "KIMI_API_KEY",
    "KALNOR_ANTHROPIC_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "FAL_AI",
];
/// Name suffixes that identify an environment variable as a secret.
const ENDUNGEN: &[&str] = &["_API_KEY", "_TOKEN", "_SECRET", "_PASSWORD", "_PASSWD"];

/// Replaces every value (at least 8 characters) with `[geschwärzt:NAME]`;
/// longer values first.
pub fn schwaerzen(text: &str, geheim: &[(String, String)]) -> String {
    werte_ersetzen(text, geheim, &[])
}

fn werte_ersetzen(text: &str, geheim: &[(String, String)], aktiv: &[(String, String)]) -> String {
    let mut liste: Vec<_> = aktiv
        .iter()
        .chain(
            geheim
                .iter()
                .filter(|(_, w)| w.chars().count() >= SCHWAERZEN_MIN),
        )
        .collect();
    liste.sort_by_key(|(_, w)| std::cmp::Reverse(w.len()));
    let mut aus = text.to_owned();
    for (name, wert) in liste {
        if aus.contains(wert.as_str()) {
            aus = aus.replace(wert.as_str(), &format!("[geschwärzt:{name}]"));
        }
    }
    aus
}

/// Redacts all strings in a JSON value (keys, values, and numbers).
pub fn schwaerzen_wert(wert: &Value, geheim: &[(String, String)]) -> Value {
    match wert {
        Value::String(t) => Value::String(schwaerzen(t, geheim)),
        Value::Array(l) => Value::Array(l.iter().map(|w| schwaerzen_wert(w, geheim)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, w)| (schwaerzen(k, geheim), schwaerzen_wert(w, geheim)))
                .collect(),
        ),
        Value::Number(n) => {
            // Numbers whose decimal representation is or contains a secret.
            let text = n.to_string();
            for (name, w) in geheim {
                if w.chars().count() >= SCHWAERZEN_MIN && text.contains(w.as_str()) {
                    return Value::String(format!("[geschwärzt:{name}]"));
                }
            }
            wert.clone()
        }
        anderes => anderes.clone(),
    }
}

/// Returns whether `name` is the name of a secret variable.
#[must_use]
pub fn geheimer_name(name: &str) -> bool {
    BEKANNTE_NAMEN.contains(&name)
        || ENDUNGEN.iter().any(|e| name.ends_with(e))
        || matches!(name, "API_KEY" | "TOKEN" | "SECRET")
}

/// Values of secret variables from a variable list (at least 12 characters,
/// no whitespace, not an absolute path).
pub fn geheimnisse_aus<I>(variablen: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    variablen
        .into_iter()
        .filter(|(name, wert)| {
            geheimer_name(name)
                && wert.chars().count() >= UMGEBUNG_MIN
                && !wert.chars().any(char::is_whitespace)
                && !wert.starts_with('/')
        })
        .collect()
}

/// Values of secret variables from the current environment.
pub fn umgebungs_geheimnisse() -> Vec<(String, String)> {
    geheimnisse_aus(
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
    )
}

/// Full filter for free text: environment values first, then patterns.
pub fn filtern(text: &str) -> String {
    if text.len() < AKTIV_MIN {
        return text.to_owned();
    }
    muster_schwaerzen(&alle_werte(text, &umgebungs_geheimnisse()))
}

/// Display filter for responses and code block downloads: redacts registered
/// secrets ([`registriere_geheimnis`]), environment values, and secret patterns.
#[must_use]
pub fn filtere_anzeige(text: &str) -> String {
    filtern(text)
}

/// Full filter for a JSON value (strings and keys). Numbers and other
/// non-text values remain unchanged (no type change). The environment is read
/// only once.
pub fn filtern_wert(wert: &Value) -> Value {
    filtern_wert_mit(wert, &umgebungs_geheimnisse())
}

/// Like `filtern_wert`, using an explicit secret list.
pub fn filtern_wert_mit(wert: &Value, geheim: &[(String, String)]) -> Value {
    match wert {
        Value::String(t) => Value::String(muster_schwaerzen(&alle_werte(t, geheim))),
        Value::Array(l) => Value::Array(l.iter().map(|w| filtern_wert_mit(w, geheim)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, w)| {
                    // Structured: a secret name as a key redacts a plausible
                    // string value (same value rules as assignments).
                    let wert = match w {
                        Value::String(t)
                            if schluessel_ist_geheimnis(k)
                                && !t.starts_with('/')
                                && !t.contains('(')
                                && wert_plausibel(t.as_bytes()) =>
                        {
                            Value::String(ersatz("zuweisung"))
                        }
                        _ => filtern_wert_mit(w, geheim),
                    };
                    (muster_schwaerzen(&alle_werte(k, geheim)), wert)
                })
                .collect(),
        ),
        anderes => anderes.clone(),
    }
}

/// Filters the text of a JSON document without restructuring it: only the
/// contents of string literals are filtered; key order, numbers, and
/// whitespace remain byte-for-byte intact. Unchanged literals keep their
/// original spelling. Invalid literals remain unchanged.
pub fn filtern_json_text(text: &str) -> String {
    let geheim = umgebungs_geheimnisse();
    let b = text.as_bytes();
    let mut aus = String::with_capacity(text.len());
    let mut i = 0;
    let mut kopiert = 0;
    while i < b.len() {
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < b.len() && b[i] != b'"' {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        let ende = (i + 1).min(b.len());
        i = ende;
        let literal = &text[start..ende];
        if let Ok(inhalt) = serde_json::from_str::<String>(literal) {
            let gefiltert = muster_schwaerzen(&alle_werte(&inhalt, &geheim));
            if gefiltert != inhalt
                && let Ok(neu) = serde_json::to_string(&gefiltert)
            {
                aus.push_str(&text[kopiert..start]);
                aus.push_str(&neu);
                kopiert = ende;
            }
        }
    }
    aus.push_str(&text[kopiert..]);
    aus
}

fn ersatz(art: &str) -> String {
    format!("[geschwärzt:{art}]")
}

fn alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn lauf(bytes: &[u8], ab: usize, ok: impl Fn(u8) -> bool) -> usize {
    let mut i = ab;
    while i < bytes.len() && ok(bytes[i]) {
        i += 1;
    }
    i
}

/// Match: (start of secret, end, kind).
type Treffer = (usize, usize, &'static str);

fn hat_ziffer(b: &[u8]) -> bool {
    b.iter().any(u8::is_ascii_digit)
}

fn praefix_treffer(b: &[u8], i: usize) -> Option<Treffer> {
    let rest = &b[i..];
    // Keys contain at least one digit (not `task-assessment-...`).
    let token = |p: usize, ok: fn(u8) -> bool, min: usize, ziffer: bool| {
        let ende = lauf(b, i + p, ok);
        (ende - (i + p) >= min && (!ziffer || hat_ziffer(&b[i + p..ende]))).then_some(ende)
    };
    if rest.starts_with(b"sk-ant-") {
        return token(7, |c| alnum(c) || c == b'_' || c == b'-', 20, true)
            .map(|e| (i, e, "anthropic-schluessel"));
    }
    if rest.starts_with(b"sk-") {
        return token(3, |c| alnum(c) || c == b'_' || c == b'-', 20, true)
            .map(|e| (i, e, "sk-schluessel"));
    }
    if rest.starts_with(b"github_pat_") {
        return token(11, |c| alnum(c) || c == b'_', 22, false).map(|e| (i, e, "github-token"));
    }
    for p in [&b"ghp_"[..], b"gho_", b"ghu_", b"ghs_", b"ghr_"] {
        if rest.starts_with(p) {
            return token(4, alnum, 30, false).map(|e| (i, e, "github-token"));
        }
    }
    if rest.starts_with(b"glpat-") {
        return token(6, |c| alnum(c) || c == b'_' || c == b'-', 16, false)
            .map(|e| (i, e, "gitlab-token"));
    }
    if rest.starts_with(b"AKIA") || rest.starts_with(b"ASIA") {
        let ende = lauf(b, i + 4, |c| c.is_ascii_digit() || c.is_ascii_uppercase());
        return (ende - (i + 4) == 16).then_some((i, ende, "aws-schluessel"));
    }
    if rest.starts_with(b"xox") && rest.len() > 4 && b"bpars".contains(&rest[3]) && rest[4] == b'-'
    {
        return token(5, |c| alnum(c) || c == b'-', 10, false).map(|e| (i, e, "slack-token"));
    }
    None
}

/// `Bearer <token>` and `Authorization: Basic <token>`.
fn bearer_treffer(b: &[u8], i: usize) -> Option<Treffer> {
    let kopf = b.get(i..i + 6)?;
    let basic = kopf.eq_ignore_ascii_case(b"basic ");
    if !basic && !b.get(i..i + 7)?.eq_ignore_ascii_case(b"bearer ") {
        return None;
    }
    let start = i + if basic { 6 } else { 7 };
    let ende = lauf(b, start, |c| alnum(c) || b"._~+/=-".contains(&c));
    if basic {
        // Only directly after `Authorization:`, otherwise it is an ordinary word.
        let davor = std::str::from_utf8(&b[..i]).ok()?;
        let davor = davor.trim_end_matches([' ', ':', '"', '\'', '\\']);
        if !davor.to_ascii_lowercase().ends_with("authorization") {
            return None;
        }
        return (ende - start >= 8).then_some((start, ende, "basic-zugang"));
    }
    (ende - start >= 16).then_some((start, ende, "bearer-token"))
}

fn base64_zeichen(c: u8) -> bool {
    alnum(c) || c == b'+' || c == b'/' || c == b'='
}

/// State of a private key block after `pem_fortsetzung`.
#[derive(PartialEq, Clone, Copy)]
enum PemStand {
    /// Found `-----END ...-----`.
    MitEnd,
    /// A line not belonging to the block terminated it without END.
    OhneEnd,
    /// The text ended in the middle of the block.
    Offen,
}

/// Continues a private key block from `ab` (after the header or on a
/// continuation line): only contiguous Base64 lines (and `Name: Value` header
/// lines of encrypted keys; separated by real or escaped `\n`) up to
/// `-----END ...-----`. Returns the end offset of the block and its state.
fn pem_fortsetzung(text: &str, ab: usize) -> (usize, PemStand) {
    let b = text.as_bytes();
    let mut pos = ab;
    let mut ende = ab;
    loop {
        // Skip line separators (real and escaped newlines).
        loop {
            match b.get(pos) {
                Some(b'\n' | b'\r') => pos += 1,
                Some(b'\\') if matches!(b.get(pos + 1), Some(b'n' | b'r')) => pos += 2,
                _ => break,
            }
        }
        if pos >= b.len() {
            return (ende, PemStand::Offen);
        }
        let seg_ende = {
            let mut k = pos;
            while k < b.len()
                && b[k] != b'\n'
                && b[k] != b'\r'
                && !(b[k] == b'\\' && matches!(b.get(k + 1), Some(b'n' | b'r')))
            {
                k += 1;
            }
            k
        };
        let seg = &text[pos..seg_ende];
        if let Some(nach) = seg.strip_prefix("-----END ") {
            let e = nach.find("-----").map_or(seg_ende, |q| pos + 9 + q + 5);
            return (e, PemStand::MitEnd);
        }
        let kopfzeile = seg.contains(": ")
            && seg.as_bytes()[0].is_ascii_alphabetic()
            && seg.bytes().all(|c| alnum(c) || b"-: ,._".contains(&c));
        if seg.len() <= 100 && (seg.bytes().all(base64_zeichen) || kopfzeile) {
            ende = seg_ende;
            pos = seg_ende;
            continue;
        }
        return (ende, PemStand::OhneEnd);
    }
}

fn pem_treffer(text: &str, i: usize, offen: &mut bool) -> Option<Treffer> {
    let kopf = text[i..].strip_prefix("-----BEGIN ")?;
    let kopf_ende = kopf.find("-----")?;
    if !kopf[..kopf_ende].contains("PRIVATE KEY") {
        return None;
    }
    let nach_kopf = i + 11 + kopf_ende + 5;
    // Only contiguous Base64 lines up to the matching END; otherwise treat
    // as without END (header plus preceding Base64 lines).
    let (e, stand) = pem_fortsetzung(text, nach_kopf);
    *offen = stand == PemStand::Offen;
    Some((i, e.max(nach_kopf), "privater-schluessel"))
}

const NAMEN_ENDEN: [&str; 7] = [
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "CREDENTIALS",
];
/// Name prefixes before `KEY` that do not denote an access key.
const KEY_AUSNAHMEN: [&str; 6] = ["PRIMARY", "SORT", "CACHE", "PUBLIC", "FOREIGN", "PARTITION"];

fn ist_platzhalter(wert: &str) -> bool {
    let klein = wert.to_ascii_lowercase();
    [
        "your",
        "change",
        "example",
        "placeholder",
        "replace",
        "insert",
        "dummy",
        "sample",
        "todo",
    ]
    .iter()
    .any(|p| klein.starts_with(p))
        || klein.contains("xxxx")
        || wert.bytes().all(|c| c == wert.as_bytes()[0])
}

/// Value rule: mixed digit and letter or at least 16 characters, not a
/// placeholder.
fn wert_plausibel(wert: &[u8]) -> bool {
    let text = std::str::from_utf8(wert).unwrap_or("");
    if text.len() < 8 || ist_platzhalter(text) {
        return false;
    }
    let ziffer = wert.iter().any(u8::is_ascii_digit);
    let buchstabe = wert.iter().any(u8::is_ascii_alphabetic);
    (ziffer && buchstabe) || wert.len() >= 16
}

/// Name rule for assignments and JSON keys: last segment is
/// `KEY`, `TOKEN`, `SECRET`, `PASSWORD`, `PASSWD`, or `CREDENTIAL(S)`; a
/// standalone `key` does not match, nor does `*_KEY` after `PRIMARY_`,
/// `SORT_`, `CACHE_`, `PUBLIC_`, `FOREIGN_`, `PARTITION_`.
fn schluessel_ist_geheimnis(name: &str) -> bool {
    let name = name.to_ascii_uppercase().replace('-', "_");
    let teile: Vec<&str> = name.split('_').filter(|t| !t.is_empty()).collect();
    let Some(letzter) = teile.last() else {
        return false;
    };
    if !NAMEN_ENDEN.contains(letzter) {
        return false;
    }
    if *letzter == "KEY" {
        return teile.len() >= 2 && !KEY_AUSNAHMEN.contains(&teile[teile.len() - 2]);
    }
    true
}

/// `NAME=value`, `name: value`, `--api-key=value`, `"password": "value"` with
/// secret names (case-insensitive, `-` treated as `_`). Whitespace around
/// `=` is not allowed (code), while after `:` it is (YAML, JSON).
fn zuweisung_treffer(b: &[u8], i: usize) -> Option<Treffer> {
    let name_ende = lauf(b, i, |c| alnum(c) || c == b'_' || c == b'-');
    // Cheap precheck on the last name segment before allocating anything.
    let roh = &b[i..name_ende];
    let teil_start = roh
        .iter()
        .rposition(|c| *c == b'_' || *c == b'-')
        .map_or(0, |p| p + 1);
    let letzter_roh = &roh[teil_start..];
    if !NAMEN_ENDEN
        .iter()
        .any(|n| n.as_bytes().eq_ignore_ascii_case(letzter_roh))
    {
        return None;
    }
    if !schluessel_ist_geheimnis(std::str::from_utf8(roh).ok()?) {
        return None;
    }
    let mut p = lauf(b, name_ende, |c| matches!(c, b'"' | b'\'' | b'\\'));
    while b.get(p) == Some(&b' ') {
        p += 1;
    }
    let trenner = *b.get(p)?;
    if trenner != b':' && trenner != b'=' {
        return None;
    }
    if trenner == b'=' && p != lauf(b, name_ende, |c| matches!(c, b'"' | b'\'' | b'\\')) {
        return None;
    }
    p += 1;
    if trenner == b':' {
        while b.get(p) == Some(&b' ') {
            p += 1;
        }
    }
    let start = lauf(b, p, |c| matches!(c, b'"' | b'\'' | b'\\'));
    let ende = lauf(b, start, |c| alnum(c) || b"+/_~-=".contains(&c));
    let wert = &b[start..ende];
    // Paths and function calls are not secrets.
    if wert.first() == Some(&b'/') || b.get(ende) == Some(&b'(') {
        return None;
    }
    // After `:` (type annotation, YAML, JSON): only values with a digit or in
    // quotes (`token: CancellationToken` is a type).
    if trenner == b':' && !hat_ziffer(wert) && start == p {
        return None;
    }
    wert_plausibel(wert).then_some((start, ende, "zuweisung"))
}

/// Word boundary before position `i`: no letter, digit, or `_` before it;
/// a JSON escape (`\n`, `\r`, `\t`, `\"`) before it counts as a boundary.
fn wortgrenze(b: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let v = b[i - 1];
    if !(alnum(v) || v == b'_') {
        return true;
    }
    i >= 2 && b[i - 2] == b'\\' && matches!(v, b'n' | b'r' | b't')
}

/// Redacts common secret patterns in `text`.
pub fn muster_schwaerzen(text: &str) -> String {
    let mut offen = false;
    muster_schwaerzen_mit(text, &mut offen)
}

/// Like `muster_schwaerzen`; `offen` tracks an open private key block across
/// multiple calls (line-by-line processing).
pub fn muster_schwaerzen_mit(text: &str, offen: &mut bool) -> String {
    let b = text.as_bytes();
    let mut aus = String::new();
    let mut kopiert = 0;
    let mut i = 0;
    if *offen {
        let (ende, stand) = pem_fortsetzung(text, 0);
        *offen = stand == PemStand::Offen;
        // Continuation lines of an open block are dropped without replacement.
        kopiert = ende;
        i = ende;
    }
    while i < b.len() {
        let c = b[i];
        let treffer = if c == b'-' && b[i..].starts_with(b"-----BEGIN ") {
            pem_treffer(text, i, offen)
        } else if !c.is_ascii() || !wortgrenze(b, i) {
            None
        } else if matches!(c, b'B' | b'b') {
            bearer_treffer(b, i).or_else(|| zuweisung_treffer(b, i))
        } else if c.is_ascii_alphabetic() {
            praefix_treffer(b, i).or_else(|| zuweisung_treffer(b, i))
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            zuweisung_treffer(b, i + 2)
        } else {
            None
        };
        match treffer {
            Some((start, ende, art)) => {
                aus.push_str(&text[kopiert..start]);
                aus.push_str(&ersatz(art));
                kopiert = ende;
                i = ende;
            }
            None => i += 1,
        }
    }
    if kopiert == 0 {
        return text.to_owned();
    }
    aus.push_str(&text[kopiert..]);
    aus
}

/// Stateful line-by-line filter for streams (raw stream): keeps the
/// environment list and any open private key block across calls.
pub struct StromFilter {
    geheim: Vec<(String, String)>,
    pem_offen: bool,
}

impl Default for StromFilter {
    fn default() -> Self {
        Self::neu()
    }
}

impl StromFilter {
    /// Reads the environment once.
    pub fn neu() -> Self {
        Self {
            geheim: umgebungs_geheimnisse(),
            pem_offen: false,
        }
    }

    /// Re-reads active keys on every chunk, including after later registration.
    pub fn text(&mut self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let ersetzt = alle_werte(text, &self.geheim);
        muster_schwaerzen_mit(&ersetzt, &mut self.pem_offen)
    }

    /// Returns the safe portion of an overlong, still-open line.
    /// A potential key prefix and any incomplete UTF-8 sequence stay in
    /// `puffer`. Replace full values first so a suffix that is also a prefix
    /// cannot split a complete match.
    pub fn offener_block(&mut self, puffer: &mut Vec<u8>) -> Vec<u8> {
        let roh = std::mem::take(puffer);
        let Some(letzter) = roh.utf8_chunks().last() else {
            return Vec::new();
        };
        let start = roh.len() - letzter.valid().len() - letzter.invalid().len();
        let mut aus = self.bytes(&roh[..start]);
        let (text, rest) = {
            let liste = AKTIV.lock().ok();
            let aktiv = liste.as_deref().map_or(&[][..], Vec::as_slice);
            let text = werte_ersetzen(letzter.valid(), &self.geheim, aktiv);
            let rest = self
                .geheim
                .iter()
                .chain(aktiv)
                .map(|(_, wert)| {
                    let max = wert.len().saturating_sub(1).min(text.len());
                    (1..=max)
                        .rev()
                        .find(|&n| text.as_bytes().ends_with(&wert.as_bytes()[..n]))
                        .unwrap_or(0)
                })
                .max()
                .unwrap_or(0);
            (text, rest)
        };
        // A UTF-8 prefix that ends with valid text is complete.
        let (frei, halten) = text.split_at(text.len() - rest);
        aus.extend_from_slice(muster_schwaerzen_mit(frei, &mut self.pem_offen).as_bytes());
        puffer.extend_from_slice(halten.as_bytes());
        puffer.extend_from_slice(letzter.invalid());
        aus
    }

    /// Filters bytes: valid UTF-8 chunks individually, invalid bytes remain
    /// unchanged.
    pub fn bytes(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut aus = Vec::with_capacity(bytes.len());
        for stueck in bytes.utf8_chunks() {
            if !stueck.valid().is_empty() {
                aus.extend_from_slice(self.text(stueck.valid()).as_bytes());
            }
            aus.extend_from_slice(stueck.invalid());
        }
        aus
    }
}

/// Number of complete words held back by [`DeltaFilter`]: patterns like
/// `Bearer <token>` or `NAME = "value"` span multiple words.
const HALT_WOERTER: usize = 3;
/// Maximum hold-buffer size in bytes; text without whitespace is flushed in
/// chunks before exceeding this limit (no unbounded buffering).
const HALT_MAX: usize = 4096;
/// Bytes retained when forcibly flushing the buffer.
const HALT_REST: usize = 512;
/// Live-display replacement for a token that cannot be split safely anywhere.
const LANGES_TOKEN: &str = "[gekürzt: langes Token]";

/// Characters allowed in keys and tokens (forced flush never cuts inside them).
fn ist_token_zeichen(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '/' | '=' | '~' | '.' | '-')
}

/// Filter for stream text deltas (live display): applies the same rules as
/// [`filtern`] (environment values, active run key, patterns), but holds back
/// the last words so a secret split across chunk boundaries is never emitted
/// unredacted. The concatenation of all outputs (`push` and `ende`) matches
/// [`filtern`] on the full text; the only exception is a single token with no
/// safe split point past 4 KiB, which the live display replaces with
/// `[gekürzt: langes Token]`.
pub struct DeltaFilter {
    filter: StromFilter,
    puffer: String,
    /// Currently discarding an overlong token (remainder up to the next non-token character).
    verwerfe_token: bool,
}

impl Default for DeltaFilter {
    fn default() -> Self {
        Self::neu()
    }
}

/// Omits contents: buffer and secret list never appear in `Debug` output.
impl std::fmt::Debug for DeltaFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeltaFilter")
            .field("gepuffert_bytes", &self.puffer.len())
            .finish_non_exhaustive()
    }
}

impl DeltaFilter {
    /// Reads the environment once.
    pub fn neu() -> Self {
        Self::mit(umgebungs_geheimnisse())
    }

    /// Uses an explicit secret list (tests).
    pub fn mit(geheim: Vec<(String, String)>) -> Self {
        Self {
            filter: StromFilter {
                geheim,
                pem_offen: false,
            },
            puffer: String::new(),
            verwerfe_token: false,
        }
    }

    /// Pulls `grenze` back before any private key block it would cut through:
    /// never inside a `-----BEGIN ...-----` line, and a block without
    /// `-----END` stays completely in the buffer (up to the forced limit).
    fn pem_schutz(&self, mut grenze: usize) -> usize {
        for (p, _) in self.puffer.match_indices("-----BEGIN") {
            let nach = p + "-----BEGIN".len();
            let Some(zu) = self.puffer[nach..].find("-----") else {
                grenze = grenze.min(p);
                continue;
            };
            let kopf_ende = nach + zu + 5;
            if grenze <= p {
                continue;
            }
            // Keep the whole block in the buffer until the `-----END ...-----` line arrives.
            let block_ende = self.puffer[kopf_ende..].find("-----END").and_then(|e| {
                let nach_end = kopf_ende + e + "-----END".len();
                self.puffer[nach_end..]
                    .find("-----")
                    .map(|z| nach_end + z + 5)
            });
            match block_ende {
                Some(ende) if grenze >= ende => {}
                _ => grenze = p,
            }
        }
        grenze
    }

    /// Byte offset up to which the buffer may be released.
    fn freigabe_grenze(&self) -> usize {
        // Word starts: non-whitespace after whitespace or at offset 0.
        let mut starts: Vec<usize> = Vec::new();
        let mut vorher_leer = true;
        for (i, c) in self.puffer.char_indices() {
            let leer = c.is_whitespace();
            if !leer && vorher_leer {
                starts.push(i);
            }
            vorher_leer = leer;
        }
        // Do not split between keyword and value (`Bearer tok`, `NAME = value`, `"k": "v"`).
        let wort = |k: usize| -> &str {
            let ende = starts.get(k + 1).copied().unwrap_or(self.puffer.len());
            self.puffer[starts[k]..ende].trim_end()
        };
        let erlaubt = |k: usize| -> bool {
            let davor = wort(k - 1);
            let danach = wort(k);
            // Characters before the keyword (`"Bearer`, `("Bearer`, `(Basic`, backtick) do not count.
            let klein = davor.to_ascii_lowercase();
            !(davor.ends_with([':', '='])
                || klein.ends_with("bearer")
                || klein.ends_with("basic")
                || danach.starts_with(['=', ':']))
        };
        let mut grenze = 0;
        if starts.len() > HALT_WOERTER {
            let mut k = starts.len() - HALT_WOERTER;
            while k > 0 && !erlaubt(k) {
                k -= 1;
            }
            if k > 0 {
                grenze = starts[k];
            }
        }
        grenze = self.pem_schutz(grenze);
        if self.puffer.len() > HALT_MAX {
            // Forced flush: back off to the last character outside token
            // characters; never cut through the middle of a token.
            let mut zwang = self.puffer.len() - HALT_REST;
            while !self.puffer.is_char_boundary(zwang) {
                zwang -= 1;
            }
            if let Some((i, c)) = self.puffer[..zwang]
                .char_indices()
                .rev()
                .find(|(_, c)| !ist_token_zeichen(*c))
            {
                grenze = grenze.max(self.pem_schutz(i + c.len_utf8()));
            }
        }
        grenze
    }

    /// Accepts a delta and returns the filtered portion that is now safe to emit.
    pub fn push(&mut self, delta: &str) -> String {
        let mut delta = delta;
        let mut aus = String::new();
        if self.verwerfe_token {
            // Remainder of an overlong token: discard until the first non-token character.
            match delta.find(|c: char| !ist_token_zeichen(c)) {
                Some(i) => {
                    delta = &delta[i..];
                    self.verwerfe_token = false;
                }
                None => return aus,
            }
        }
        self.puffer.push_str(delta);
        let grenze = self.freigabe_grenze();
        if grenze > 0 {
            let frei: String = self.puffer.drain(..grenze).collect();
            aus.push_str(&self.filter.text(&frei));
        }
        if self.puffer.len() > HALT_MAX {
            // Single overlong token without a safe split point: replace it as a
            // whole in the live display (the ledger receives the fully filtered text).
            let ende = self
                .puffer
                .find(|c: char| !ist_token_zeichen(c))
                .unwrap_or(self.puffer.len());
            self.verwerfe_token = ende == self.puffer.len();
            self.puffer.drain(..ende);
            aus.push_str(LANGES_TOKEN);
        }
        aus
    }

    /// Flushes the remaining buffer (end of segment).
    pub fn ende(&mut self) -> String {
        let rest = std::mem::take(&mut self.puffer);
        self.filter.text(&rest)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn aktiver_schluessel_wird_ab_sechs_zeichen_geschwaerzt() {
        // Shorter than UMGEBUNG_MIN: the environment rule does not capture it.
        let kurz = "kz-Qx7r9";
        assert!(
            geheimnisse_aus([("KURZ_API_KEY".to_owned(), kurz.to_owned())]).is_empty(),
            "Voraussetzung: Umgebungsregel erfasst kurze Werte nicht"
        );
        aktiven_schluessel_merken("KURZ_API_KEY", kurz);
        aktiven_schluessel_merken("ZU_KURZ_API_KEY", "abc12");
        let text = format!("bad key {kurz} und abc12");
        let aus = filtern(&text);
        assert!(!aus.contains(kurz), "{aus}");
        assert!(aus.contains("[geschwärzt:KURZ_API_KEY]"), "{aus}");
        assert!(aus.contains("abc12"), "unter AKTIV_MIN bleibt es: {aus}");
        let lang = format!("vor{kurz}nach");
        let geheim = [("LANG".to_owned(), lang.clone())];
        assert_eq!(alle_werte(&lang, &geheim), "[geschwärzt:LANG]");
        let w = filtern_wert(&serde_json::json!({kurz: text}));
        assert!(!w.to_string().contains(kurz), "{w}");
        let j = filtern_json_text(&serde_json::json!({"m": text}).to_string());
        assert!(!j.contains(kurz), "{j}");
    }

    use super::*;
    use serde_json::json;

    fn tok(n: usize) -> String {
        "aB3xQ9zT".chars().cycle().take(n).collect()
    }

    #[test]
    fn delta_filter_schwaerzt_ueber_chunkgrenzen_wie_filtern() {
        let wert = "geheim-Wert-0123456789abcdef";
        let geheim = vec![("DEMO_API_KEY".to_owned(), wert.to_owned())];
        let text = format!(
            "Der Schluessel ist {wert} und dazu Authorization: Bearer {} fertig, mehr Text danach\nnoch eine Zeile",
            tok(30)
        );
        // Split at every boundary (char-by-char) and in 7-character chunks.
        for breite in [1_usize, 3, 7, 50] {
            let mut f = DeltaFilter::mit(geheim.clone());
            let mut aus = String::new();
            let zeichen: Vec<char> = text.chars().collect();
            for stueck in zeichen.chunks(breite) {
                aus.push_str(&f.push(&stueck.iter().collect::<String>()));
            }
            aus.push_str(&f.ende());
            assert!(!aus.contains(wert), "{breite}: {aus}");
            assert!(!aus.contains("aB3xQ9zT"), "{breite}: {aus}");
            assert!(aus.contains("[geschwärzt:DEMO_API_KEY]"), "{breite}: {aus}");
            assert!(aus.ends_with("noch eine Zeile"), "{breite}: {aus}");
        }
    }

    /// Reference: the full filter on the entire text (as applied by the ledger).
    fn referenz(text: &str, geheim: &[(String, String)]) -> String {
        muster_schwaerzen(&alle_werte(text, geheim))
    }

    fn zerlegt(text: &str, breite: usize, geheim: &[(String, String)]) -> String {
        let mut f = DeltaFilter::mit(geheim.to_vec());
        let zeichen: Vec<char> = text.chars().collect();
        let mut aus = String::new();
        for stueck in zeichen.chunks(breite) {
            aus.push_str(&f.push(&stueck.iter().collect::<String>()));
        }
        aus.push_str(&f.ende());
        aus
    }

    /// Property: for every split width, the concatenated output equals the
    /// full filter on the entire text (required for secrets up to the forced limit).
    #[test]
    fn delta_filter_gleicht_dem_gesamtfilter_fuer_jede_zerlegung() {
        let wert = "QwErTy0123456789ZxCv";
        let geheim = vec![("DEMO_API_KEY".to_owned(), wert.to_owned())];
        let tok = "abcdEFGH1234ijklMNOP5678qrst";
        let sk = "sk-0123456789abcdefghijABCDEFGHIJ";
        let ghp = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let koerper =
            "MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gunVTLw7onLRnrq0";
        let eingaben = vec![
            format!("Authorization: Bearer {tok} a b c d"),
            format!("Authorization: \"Bearer {tok}\" a b c d"),
            format!("x `Bearer {tok}` a b c d e"),
            format!("headers=(\"Bearer {tok}\") a b c d"),
            format!("h: (Bearer {tok}) a b c d e f"),
            format!("Authorization: Basic {tok} a b c d"),
            format!("Authorization: \"Basic {tok}\" a b c d"),
            format!("vor {sk} nach a b c d"),
            format!("a b c,{sk},d e f g"),
            format!("{wert} am Anfang und a b c d"),
            format!("a b c d {wert} am Ende"),
            format!("export GITHUB_TOKEN=\"{ghp}\" und dann a b c d"),
            "password = \"Zq9wX3kLp0Rt7uVb\" ok a b c".to_owned(),
            "\"api_key\":\n\"Zq9wX3kLp0Rt7uVb2NmC\" a b c".to_owned(),
            format!(
                "vor\n-----BEGIN OPENSSH PRIVATE KEY-----\n{koerper}\n{koerper}\n-----END OPENSSH PRIVATE KEY-----\nnach a b c"
            ),
            format!(
                "{{\"key\": \"-----BEGIN PRIVATE KEY-----\\n{koerper}\\n{koerper}\\n-----END PRIVATE KEY-----\\n\"}} a b c"
            ),
            format!(
                "a b c d -----BEGIN RSA PRIVATE KEY-----\n{koerper}\n-----END RSA PRIVATE KEY----- e f g h"
            ),
            "Ganz normaler Text mit Umlauten: schöne Grüße 👋, Zeile.\nNoch eine.".to_owned(),
        ];
        for text in &eingaben {
            let soll = referenz(text, &geheim);
            for breite in 1..=text.chars().count().min(160) {
                let ist = zerlegt(text, breite, &geheim);
                assert_eq!(ist, soll, "Breite {breite}, Eingabe {text:?}");
            }
        }
    }

    #[test]
    fn delta_filter_zwangsfreigabe_schneidet_kein_token_durch() {
        let sk = "sk-0123456789abcdefghijABCDEFGHIJ";
        // Place the key at every offset around the 4 KiB boundary; whitespace before and after.
        for vor in (3500usize..3600).step_by(9) {
            let text = format!("{} ,{sk}, {}", "x".repeat(vor), "y".repeat(2000));
            let f = zerlegt(&text, 1, &[]);
            assert!(
                !f.contains("0123456789") && !f.contains("ABCDEFGHIJ"),
                "{vor}"
            );
        }
        let wert = "QwErTy0123456789ZxCv";
        let g = vec![("DEMO_API_KEY".to_owned(), wert.to_owned())];
        for vor in (3560usize..3600).step_by(7) {
            let text = format!("{} {wert} {}", "x".repeat(vor), "y".repeat(2000));
            let f = zerlegt(&text, 1, &g);
            assert!(
                !f.contains("QwErTy0123") && !f.contains("456789ZxCv"),
                "{vor}"
            );
        }
        // Single overlong token without a split point: replaced wholesale, remainder discarded.
        let lang = format!("anfang {} ende", "A1b2".repeat(3000));
        let f = zerlegt(&lang, 7, &[]);
        assert!(f.starts_with("anfang "), "{f}");
        assert!(
            f.contains("[gekürzt: langes Token]"),
            "{}",
            &f[..60.min(f.len())]
        );
        assert!(f.len() < 200, "{}", f.len());
        assert!(f.ends_with(" ende"), "{f}");
    }

    #[test]
    fn delta_filter_haelt_pem_kopfzeile_und_gibt_klartext_unveraendert_aus() {
        let mut f = DeltaFilter::mit(Vec::new());
        let mut aus = String::new();
        for stueck in [
            "vor ",
            "-----BEGIN OPENSSH ",
            "PRIVATE KEY-----\nAAAA\nBBBB\n-----END OPENSSH PRIVATE KEY-----\nnach",
        ] {
            aus.push_str(&f.push(stueck));
        }
        aus.push_str(&f.ende());
        assert!(!aus.contains("AAAA") && !aus.contains("BEGIN"), "{aus}");
        assert!(aus.starts_with("vor ") && aus.ends_with("nach"), "{aus}");
        let mut f = DeltaFilter::mit(Vec::new());
        let mut klar = f.push("Hallo Welt, schöne Grüße ");
        klar.push_str(&f.push("an alle 👋 Beteiligten"));
        klar.push_str(&f.ende());
        assert_eq!(klar, "Hallo Welt, schöne Grüße an alle 👋 Beteiligten");
    }

    #[test]
    fn muster_je_art() {
        let faelle = [
            (format!("k=sk-ant-{}", tok(30)), "anthropic-schluessel"),
            (format!("k sk-proj-{}", tok(30)), "sk-schluessel"),
            (format!("x ghp_{}", tok(36)), "github-token"),
            (format!("x gho_{}", tok(36)), "github-token"),
            (format!("x github_pat_{}", tok(40)), "github-token"),
            (format!("x glpat-{}", tok(20)), "gitlab-token"),
            ("id AKIAABCDEFGHIJKLMNOP ende".to_owned(), "aws-schluessel"),
            (format!("t xoxb-{}", tok(24)), "slack-token"),
            (format!("t xoxp-{}", tok(24)), "slack-token"),
            (format!("Authorization: Bearer {}", tok(30)), "bearer-token"),
            ("DB_PASSWORD=hunter2hunter2".to_owned(), "zuweisung"),
            ("API_KEY=\"abcdefgh12345\"".to_owned(), "zuweisung"),
        ];
        for (text, art) in faelle {
            let aus = muster_schwaerzen(&text);
            assert!(
                aus.contains(&format!("[geschwärzt:{art}]")),
                "{text} -> {aus}"
            );
            assert!(!aus.contains("aB3xQ9zT"), "{aus}");
            assert!(!aus.contains("hunter2"), "{aus}");
        }
        assert!(muster_schwaerzen("Authorization: Bearer abc").contains("Bearer abc"));
    }

    #[test]
    fn pem_block_wird_ganz_geschwaerzt() {
        let t = "vor\n-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\nBBBB\n-----END OPENSSH PRIVATE KEY-----\nnach";
        assert_eq!(
            muster_schwaerzen(t),
            "vor\n[geschwärzt:privater-schluessel]\nnach"
        );
        let offen = "x\n-----BEGIN RSA PRIVATE KEY-----\nAAAA";
        assert_eq!(
            muster_schwaerzen(offen),
            "x\n[geschwärzt:privater-schluessel]"
        );
        let zertifikat = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----";
        assert_eq!(muster_schwaerzen(zertifikat), zertifikat);
    }

    #[test]
    fn keine_falschpositive_bei_normalem_code() {
        let faelle = [
            "let api_key = std::env::var(\"OPENAI_API_KEY\")?;",
            "export DEEPSEEK_API_KEY=$HOME_KEY",
            "API_KEY=os.environ['X']",
            "commit 4f2a9c1e8b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39",
            "task-assessment-management-processing-pipeline-run",
            "risk-assessment-for-the-whole-organization-tomorrow",
            "sk-learn und sk-kurz",
            "TOKEN=abc",
            "MONKEY_BUSINESS=abcdefghijkl",
            "KEYBOARD_LAYOUT=german_qwertz",
            "the bearer of bad news is here",
            "AKIA ohne weitere Zeichen",
            "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "ä ö ü sk-äöü ghp_ äöüß Bearer",
        ];
        for t in faelle {
            assert_eq!(muster_schwaerzen(t), t);
        }
    }

    #[test]
    fn umgebungswerte_nach_name_und_laenge() {
        let vars = vec![
            ("DEEPSEEK_API_KEY".to_owned(), "wertwertwert1234".to_owned()),
            ("FOO_TOKEN".to_owned(), "tokentokentoken99".to_owned()),
            ("MY_SECRET".to_owned(), "geheimgeheim5678".to_owned()),
            ("OPENAI_API_KEY".to_owned(), "kurz".to_owned()),
            ("PATH".to_owned(), "/usr/bin:/bin:/usr/local/bin".to_owned()),
            ("NORMAL".to_owned(), "wertwertwert1234".to_owned()),
            ("X_TOKEN".to_owned(), "/pfad/zu/einer/datei".to_owned()),
            ("Y_TOKEN".to_owned(), "mit leerraum drin ok".to_owned()),
        ];
        let g = geheimnisse_aus(vars);
        let namen: Vec<&str> = g.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(namen, ["DEEPSEEK_API_KEY", "FOO_TOKEN", "MY_SECRET"]);
        let aus = schwaerzen(
            "a wertwertwert1234 b tokentokentoken99 c geheimgeheim5678",
            &g,
        );
        assert_eq!(
            aus,
            "a [geschwärzt:DEEPSEEK_API_KEY] b [geschwärzt:FOO_TOKEN] c [geschwärzt:MY_SECRET]"
        );
    }

    #[test]
    fn json_wert_wird_rekursiv_gefiltert() {
        let g = vec![("A_TOKEN".to_owned(), "topsecretvalue123".to_owned())];
        let w = json!({"a": ["x topsecretvalue123", format!("sk-ant-{}", tok(30))], "n": 5});
        let aus = filtern_wert_mit(&w, &g);
        let text = aus.to_string();
        assert!(
            !text.contains("topsecret") && !text.contains("aB3xQ9zT"),
            "{text}"
        );
        assert_eq!(aus["n"], 5);
    }

    #[test]
    fn pem_ohne_end_schwaerzt_nur_kopf_und_basis64_zeilen() {
        let t = "{\"plan\":1}\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234abcd+/==\nAAAAB3NzaC1yc2E=\nund danach geht es normal weiter\n{\"x\":2}";
        let aus = muster_schwaerzen(t);
        assert!(!aus.contains("MIIEow") && !aus.contains("AAAAB3"), "{aus}");
        assert!(
            aus.contains("und danach geht es normal weiter\n{\"x\":2}"),
            "{aus}"
        );
        assert!(aus.starts_with("{\"plan\":1}\n"));
        // Escaped line endings (JSON text).
        let e = r#"{"t":"-----BEGIN PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234\nabc=","u":"ok"}"#;
        let aus = muster_schwaerzen(e);
        assert!(!aus.contains("MIIEow"), "{aus}");
        assert!(aus.contains(r#""u":"ok"}"#), "{aus}");
    }

    #[test]
    fn pem_zustand_haelt_ueber_zeilen() {
        let mut f = StromFilter::neu();
        let a = f.text("-----BEGIN OPENSSH PRIVATE KEY-----\n");
        let b = f.text("b3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n");
        let c = f.text("AAAAB3NzaC1yc2EAAAADAQAB\n");
        let d = f.text("-----END OPENSSH PRIVATE KEY-----\n");
        let e = f.text("normale zeile\n");
        let alles = format!("{a}{b}{c}{d}{e}");
        assert!(
            !alles.contains("b3Blbn") && !alles.contains("AAAAB3"),
            "{alles}"
        );
        assert!(!alles.contains("END OPENSSH"), "{alles}");
        assert!(alles.ends_with("normale zeile\n"));
    }

    #[test]
    fn escapte_zeilenenden_sind_wortgrenzen() {
        let k = format!("sk-ant-{}", tok(30));
        let t = format!(
            "zeile eins\\n{k}\\nBearer {}\\tDB_PASSWORD=hunter2hunter2\\n",
            tok(30)
        );
        let aus = muster_schwaerzen(&t);
        assert!(
            !aus.contains("aB3xQ9zT") && !aus.contains("hunter2"),
            "{aus}"
        );
        assert!(aus.contains("zeile eins\\n[geschwärzt:"), "{aus}");
    }

    #[test]
    fn bytes_filtern_gueltige_abschnitte_trotz_ungueltigem_utf8() {
        let k = format!("sk-ant-{}", tok(30));
        let mut roh = format!("a {k} b").into_bytes();
        roh.extend_from_slice(b"\xff\xfe");
        roh.extend_from_slice(format!(" c {k}").as_bytes());
        let aus = StromFilter::neu().bytes(&roh);
        assert!(!String::from_utf8_lossy(&aus).contains("aB3xQ9zT"));
        assert!(aus.windows(2).any(|w| w == b"\xff\xfe"));
    }

    #[test]
    fn falsch_negative_werden_erkannt() {
        for t in [
            "api_key=abcd1234efgh5678",
            "curl --api-key=abcd1234efgh5678 x",
            "x-api-key: abcd1234efgh5678",
            "Authorization: Basic dXNlcjpwYXNzd29yZDEyMw==",
            r#"{"password": "hunter2hunter2"}"#,
            r#"{"api_key":"abcd1234efgh5678","x":1}"#,
            r#"{\"secret\": \"abcd1234efgh5678\"}"#,
            "api_key: abcd1234efgh5678",
            "client_secret: abcd1234efgh5678",
            "STRIPE_SECRET_KEY=sk_abcd1234efgh",
        ] {
            let aus = muster_schwaerzen(t);
            assert!(aus.contains("[geschwärzt:"), "{t} -> {aus}");
            assert!(
                !aus.contains("abcd1234") && !aus.contains("hunter2") && !aus.contains("dXNlcjp"),
                "{aus}"
            );
        }
    }

    #[test]
    fn falsch_positive_regeln() {
        for t in [
            "PRIMARY_KEY=abcdefgh12345678",
            "SORT_KEY=abcd1234efgh5678",
            "CACHE_KEY=abcd1234efgh5678",
            "PUBLIC_KEY=abcd1234efgh5678",
            "API_KEY=your-api-key-here",
            "API_KEY=changeme123",
            "API_KEY=xxxxxxxxxxxx",
            "TOKEN=<token>",
            "API_KEY=abcdefgh",
            "api_key: Optional[str]",
            "api_key = some_function_name_here()",
            "KEY_FILE=abcd1234efgh5678",
            "sk-assessment-for-the-quarterly-review-meeting",
            "{\"max_tokens\": 4096, \"input_tokens\": 12345678}",
            "the basic functionality of the thing",
        ] {
            assert_eq!(muster_schwaerzen(t), t, "{t}");
        }
    }

    #[test]
    fn zahlen_bleiben_zahlen_und_json_text_behaelt_ordnung() {
        let g = vec![("A_TOKEN".to_owned(), "12345678901234".to_owned())];
        let w = json!({"n": 12345678901234_u64});
        assert_eq!(filtern_wert_mit(&w, &g), w);
        let k = format!("sk-ant-{}", tok(30));
        let text = format!(r#"{{"z": 1.50, "a": "x {k} y", "m": ["ä", true]}}"#);
        let aus = filtern_json_text(&text);
        assert!(
            aus.starts_with(
                r#"{"z": 1.50, "a": "x [geschwärzt:anthropic-schluessel] y", "m": ["ä", true]}"#
            ),
            "{aus}"
        );
    }

    #[test]
    fn strukturiertes_json_schwaerzt_werte_zu_geheimnisschluesseln() {
        let w = json!({
            "password": "S3cretPass99",
            "env": {"DB_PASSWORD": "hunter22xyz", "PATH": "/usr/bin:/bin"},
            "token": "/pfad/zur/datei",
            "api_key": "your-api-key-here",
            "key": "abcd1234efgh5678",
            "list": [{"client_secret": "abcd1234efgh5678"}]
        });
        let aus = filtern_wert_mit(&w, &[]);
        let t = aus.to_string();
        assert!(
            !t.contains("S3cretPass99") && !t.contains("hunter22xyz"),
            "{t}"
        );
        assert!(!t.contains("abcd1234efgh5678") || t.contains("\"key\":\"abcd1234efgh5678\""));
        assert_eq!(aus["list"][0]["client_secret"], "[geschwärzt:zuweisung]");
        // Paths, placeholders, and standalone `key` remain untouched.
        assert_eq!(aus["token"], "/pfad/zur/datei");
        assert_eq!(aus["api_key"], "your-api-key-here");
        assert_eq!(aus["key"], "abcd1234efgh5678");
        assert_eq!(aus["env"]["PATH"], "/usr/bin:/bin");
    }

    #[test]
    fn typannotationen_und_bezeichner_sind_keine_geheimnisse() {
        for t in [
            "token: CancellationToken",
            "client_secret: ClientSecretCredential",
            "key: abcd1234efgh5678",
            "\"key\": \"abcd1234efgh5678\"",
            "foreign_key: user_id_fk2",
            "PARTITION_KEY=abcd1234efgh5678",
            "--key=/etc/ssl/private/server.pem",
            "token=getToken2()",
            "let t = { token: someTokenValueHere };",
        ] {
            assert_eq!(muster_schwaerzen(t), t, "{t}");
        }
    }

    #[test]
    fn pem_nur_mit_zusammenhaengenden_basis64_zeilen_bis_zum_end() {
        let t = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234abcd\nlogzeile: etwas ganz anderes passiert hier!\nmehr text\n-----END CERTIFICATE-----\nende";
        let aus = muster_schwaerzen(t);
        assert!(!aus.contains("MIIEow"), "{aus}");
        assert!(
            aus.contains("mehr text") && aus.contains("-----END CERTIFICATE-----"),
            "{aus}"
        );
        // Encrypted key with header lines.
        let v = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,ABCD\n\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----\nrest";
        let aus = muster_schwaerzen(v);
        assert_eq!(aus, "[geschwärzt:privater-schluessel]\nrest");
    }

    #[test]
    fn umgebung_kennt_password_und_aws_secret() {
        let g = geheimnisse_aus(vec![
            ("DB_PASSWORD".to_owned(), "hunter22xyzabc".to_owned()),
            ("X_PASSWD".to_owned(), "hunter22xyzabc".to_owned()),
            (
                "AWS_SECRET_ACCESS_KEY".to_owned(),
                "abcdEFGH1234ijkl5678".to_owned(),
            ),
        ]);
        assert_eq!(g.len(), 3);
    }

    #[test]
    fn umgebung_kennt_fal_ai_und_tripo_schluessel() {
        let g = geheimnisse_aus(vec![
            ("FAL_AI".to_owned(), "fal-test-secret-key-1234".to_owned()),
            (
                "BLENDERMCP_TRIPO_API_KEY".to_owned(),
                "tripo-test-secret-key-5678".to_owned(),
            ),
        ]);
        assert_eq!(g.len(), 2);
        let aus = schwaerzen(
            "Key fal-test-secret-key-1234 und tripo-test-secret-key-5678",
            &g,
        );
        assert_eq!(
            aus,
            "Key [geschwärzt:FAL_AI] und [geschwärzt:BLENDERMCP_TRIPO_API_KEY]"
        );
    }

    #[test]
    fn registriere_geheimnis_und_filtere_anzeige_schwaerzen_kurze_custom_tokens() {
        registriere_geheimnis("CUSTOM_INTERNAL_KEY", "lanTok99");
        let aus = filtere_anzeige("Header: lanTok99 und sk-test1234567890abcdef1234567890");
        assert!(
            aus.contains("[geschwärzt:CUSTOM_INTERNAL_KEY]") && !aus.contains("lanTok99"),
            "{aus}"
        );
        assert!(
            aus.contains("[geschwärzt:sk-schluessel]")
                && !aus.contains("sk-test1234567890abcdef1234567890"),
            "{aus}"
        );
    }
}
