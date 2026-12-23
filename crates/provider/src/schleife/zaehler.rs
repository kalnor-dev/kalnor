//! Ableitung von Token-Zaehlern aus den Usage-Feldern verschiedener Anbieter.

use kalnor_protocol::Wert;
use serde_json::Value;

use crate::profil::{AnbieterProfil, UsageArt};

use super::WertOder;

/// Leitet die Token-Zaehler aus dem Usage-Objekt eines Anbieters ab.
#[must_use]
pub fn tokenzaehler(profil: &AnbieterProfil, usage: &Value) -> crate::TokenZaehler {
    match profil.usage {
        UsageArt::DeepSeek => deepseek_zaehler(usage),
        UsageArt::Kimi => kimi_zaehler(usage),
        UsageArt::Lokal => lokal_zaehler(usage),
        UsageArt::OpenAi => openai_zaehler(usage),
        UsageArt::Anthropic => anthropic_zaehler(usage),
    }
}

/// Usage nach OpenAI-Muster (OpenRouter, Mistral, Groq, vLLM, LiteLLM): `prompt_tokens` enthaelt
/// die gecachten Tokens (`prompt_tokens_details.cached_tokens`, bei DeepSeek-kompatiblen
/// Proxys `prompt_cache_hit_tokens`). Meldet der Anbieter nichts, gilt nichts als gecacht:
/// das ueberschaetzt die Kosten hoechstens, nie darunter.
pub(super) fn openai_zaehler(usage: &Value) -> crate::TokenZaehler {
    let prompt = zaehler(usage, "prompt_tokens");
    let cached = zaehler_nested(usage, "prompt_tokens_details/cached_tokens")
        .bekannt_or(zaehler(usage, "prompt_cache_hit_tokens"))
        .bekannt_or(Wert::Bekannt(0));
    let completion = zaehler(usage, "completion_tokens");
    let reasoning = zaehler_nested(usage, "completion_tokens_details/reasoning_tokens");
    let (output, reasoning) = output_und_reasoning(completion, reasoning);
    crate::TokenZaehler {
        input_uncached: subtrahiere(&prompt, &cached),
        cache_read: cached,
        cache_write: Wert::Bekannt(0),
        output,
        reasoning,
    }
}

/// Usage der Messages API: `input_tokens` zaehlt nur Tokens nach dem letzten Haltepunkt
/// (ohne Cache), Cache-Lesen und -Schreiben stehen in eigenen Feldern, `output_tokens`
/// enthaelt das Thinking (`output_tokens_details.thinking_tokens` ist der "davon"-Anteil).
/// Geschriebener Cache gilt als 1-Stunden-Tarif (`dialect.cache_ttl: 1h`, `prices.v3.json`);
/// ein Schreibzaehler fuer 5 Minuten wuerde so hoechstens zu hoch geschaetzt. Fehlen die
/// Cache-Felder bei bekanntem `input_tokens`, gilt nichts als gecacht.
pub(super) fn anthropic_zaehler(usage: &Value) -> crate::TokenZaehler {
    let input = zaehler(usage, "input_tokens");
    let bekannt = matches!(input, Wert::Bekannt(_));
    let cache = |name: &str| {
        let wert = zaehler(usage, name);
        if bekannt {
            wert.bekannt_or(Wert::Bekannt(0))
        } else {
            wert
        }
    };
    let output = zaehler(usage, "output_tokens");
    let reasoning = zaehler_nested(usage, "output_tokens_details/thinking_tokens");
    let (output, reasoning) = output_und_reasoning(output, reasoning);
    crate::TokenZaehler {
        input_uncached: input,
        cache_read: cache("cache_read_input_tokens"),
        cache_write: cache("cache_creation_input_tokens"),
        output,
        reasoning,
    }
}

pub(super) fn deepseek_zaehler(usage: &Value) -> crate::TokenZaehler {
    let prompt = zaehler(usage, "prompt_tokens");
    let hit = zaehler(usage, "prompt_cache_hit_tokens")
        .bekannt_or(zaehler_nested(usage, "prompt_tokens_details/cached_tokens"));
    let miss = zaehler(usage, "prompt_cache_miss_tokens");
    let input_uncached = miss.bekannt_or(subtrahiere(&prompt, &hit));
    let completion = zaehler(usage, "completion_tokens");
    let reasoning = zaehler_nested(usage, "completion_tokens_details/reasoning_tokens");
    let (output, reasoning) = output_und_reasoning(completion, reasoning);
    crate::TokenZaehler {
        input_uncached,
        cache_read: hit,
        cache_write: Wert::Bekannt(0),
        output,
        reasoning,
    }
}

pub(super) fn lokal_zaehler(usage: &Value) -> crate::TokenZaehler {
    // Ollama meldet nur prompt_tokens, completion_tokens und
    // prompt_tokens_details.cached_tokens. Ein Cache-Write-Zaehler existiert
    // nicht (dokumentiert in docs/provider.md), Reasoning-Tokens werden nicht
    // gemeldet.
    let prompt = zaehler(usage, "prompt_tokens");
    let completion = zaehler(usage, "completion_tokens");
    let details_da = usage
        .get("prompt_tokens_details")
        .is_some_and(Value::is_object);
    let cached = if details_da {
        zaehler_nested(usage, "prompt_tokens_details/cached_tokens").bekannt_or(Wert::Bekannt(0))
    } else {
        Wert::Unbekannt
    };
    let input_uncached = subtrahiere(&prompt, &cached);
    crate::TokenZaehler {
        input_uncached,
        cache_read: cached,
        cache_write: Wert::Bekannt(0),
        output: completion,
        reasoning: Wert::Unbekannt,
    }
}

pub(super) fn kimi_zaehler(usage: &Value) -> crate::TokenZaehler {
    let prompt = zaehler(usage, "prompt_tokens");
    // Live beobachtet (2026-11-11): Kimi laesst einen Unterzaehler in
    // prompt_tokens_details weg, wenn er 0 ist. Fehlt das ganze Objekt, bleibt
    // der Wert unbekannt.
    let details_da = usage
        .get("prompt_tokens_details")
        .is_some_and(Value::is_object);
    let unterzaehler = |name: &str| {
        let wert = zaehler_nested(usage, &format!("prompt_tokens_details/{name}"));
        if details_da {
            wert.bekannt_or(Wert::Bekannt(0))
        } else {
            wert
        }
    };
    let cached = unterzaehler("cached_tokens");
    let cache_write = unterzaehler("cache_write_tokens");
    let input_uncached = subtrahiere(&subtrahiere(&prompt, &cached), &cache_write);
    let completion = zaehler(usage, "completion_tokens");
    let reasoning = zaehler_nested(usage, "completion_tokens_details/reasoning_tokens");
    let (output, reasoning) = output_und_reasoning(completion, reasoning);
    crate::TokenZaehler {
        input_uncached,
        cache_read: cached,
        cache_write,
        output,
        reasoning,
    }
}

pub(super) fn zaehler(usage: &Value, name: &str) -> Wert<u64> {
    usage
        .get(name)
        .and_then(Value::as_u64)
        .map(Wert::Bekannt)
        .unwrap_or(Wert::Unbekannt)
}

pub(super) fn zaehler_nested(usage: &Value, pfad: &str) -> Wert<u64> {
    usage
        .pointer(&format!("/{pfad}"))
        .and_then(Value::as_u64)
        .map(Wert::Bekannt)
        .unwrap_or(Wert::Unbekannt)
}

pub(super) fn subtrahiere(a: &Wert<u64>, b: &Wert<u64>) -> Wert<u64> {
    match (a, b) {
        (Wert::Bekannt(a), Wert::Bekannt(b)) => Wert::Bekannt(a.saturating_sub(*b)),
        _ => Wert::Unbekannt,
    }
}

/// `completion_tokens` enthaelt die Reasoning-Tokens bereits; `output` bleibt
/// daher unveraendert, `reasoning` ist der "davon"-Anteil (ohne Meldung 0).
pub(super) fn output_und_reasoning(
    completion: Wert<u64>,
    reasoning: Wert<u64>,
) -> (Wert<u64>, Wert<u64>) {
    match reasoning {
        Wert::Bekannt(_) => (completion, reasoning),
        Wert::Unbekannt => match completion {
            Wert::Bekannt(_) => (completion, Wert::Bekannt(0)),
            Wert::Unbekannt => (Wert::Unbekannt, Wert::Unbekannt),
        },
    }
}
