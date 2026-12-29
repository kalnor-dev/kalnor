//! Unit-Tests fuer Werkzeugschleife, Freigabetext, Token-Zaehler und Bildeingaben.

#[cfg(test)]
mod einheit_tests {
    use super::super::zaehler::{output_und_reasoning, subtrahiere, tokenzaehler};
    use crate::profil::AnbieterProfil;
    use kalnor_protocol::Wert;

    #[test]
    fn terminal_freigabe_zeigt_alle_argumente_ohne_steuerzeichen() {
        let run = kalnor_protocol::RunId::neu().unwrap();
        let anzeigen = |ende: &str| {
            let argumente = serde_json::json!({
                "content": format!("{}\n\x1b]52;c;x\x07\u{9b}2J\u{202e}\u{2028}{ende}", "ü".repeat(4096)),
                "token": "synthetisch12345",
                "path": "ziel"
            });
            let text = super::super::freigabe::freigabe_text(
                &run,
                "apr_0000000000000000",
                "srv\n",
                "w\u{2066}",
                Some(&argumente),
            )
            .unwrap();
            assert_eq!(text.lines().count(), 4);
            assert!(!text.chars().any(|c| (c.is_control() && c != '\n')
                || crate::freigabe::ist_bidi(c)
                || c == '\u{2028}'));
            let json = text
                .lines()
                .nth(2)
                .unwrap()
                .strip_prefix("Arguments: ")
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(json).unwrap(),
                argumente
            );
            text
        };
        assert_ne!(anzeigen("A"), anzeigen("B"));
    }

    #[test]
    fn anthropic_usage_trennt_cache_lesen_schreiben_und_thinking() {
        use crate::profil::UsageArt;
        let mut profil = AnbieterProfil::deepseek("m".to_owned());
        profil.usage = UsageArt::Anthropic;
        let z = tokenzaehler(
            &profil,
            &serde_json::json!({"input_tokens": 100, "output_tokens": 300,
                "cache_read_input_tokens": 2000, "cache_creation_input_tokens": 500,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 500},
                "output_tokens_details": {"thinking_tokens": 120}}),
        );
        assert_eq!(z.input_uncached, Wert::Bekannt(100));
        assert_eq!(z.cache_read, Wert::Bekannt(2000));
        assert_eq!(z.cache_write, Wert::Bekannt(500));
        assert_eq!(z.output, Wert::Bekannt(300));
        assert_eq!(z.reasoning, Wert::Bekannt(120));
        // Ohne Cache-Felder (aber bekanntem input_tokens) gilt nichts als gecacht.
        let z = tokenzaehler(
            &profil,
            &serde_json::json!({"input_tokens": 10, "output_tokens": 5}),
        );
        assert_eq!(z.cache_read, Wert::Bekannt(0));
        assert_eq!(z.cache_write, Wert::Bekannt(0));
        assert_eq!(z.reasoning, Wert::Bekannt(0));
        // Ohne usage ist alles unbekannt.
        let z = tokenzaehler(&profil, &serde_json::json!({}));
        assert_eq!(z.input_uncached, Wert::Unbekannt);
        assert_eq!(z.cache_read, Wert::Unbekannt);
        assert_eq!(z.output, Wert::Unbekannt);
    }

    #[test]
    fn openai_usage_zieht_gecachte_tokens_ab_und_nimmt_ohne_angabe_keinen_cache_an() {
        use crate::profil::UsageArt;
        let mut profil = AnbieterProfil::deepseek("m".to_owned());
        profil.usage = UsageArt::OpenAi;
        let z = tokenzaehler(
            &profil,
            &serde_json::json!({"prompt_tokens": 1000, "completion_tokens": 200,
                "prompt_tokens_details": {"cached_tokens": 400},
                "completion_tokens_details": {"reasoning_tokens": 50}}),
        );
        assert_eq!(z.input_uncached, Wert::Bekannt(600));
        assert_eq!(z.cache_read, Wert::Bekannt(400));
        assert_eq!(z.output, Wert::Bekannt(200));
        assert_eq!(z.reasoning, Wert::Bekannt(50));
        let z = tokenzaehler(
            &profil,
            &serde_json::json!({"prompt_tokens": 1000, "completion_tokens": 200}),
        );
        assert_eq!(z.input_uncached, Wert::Bekannt(1000));
        assert_eq!(z.cache_read, Wert::Bekannt(0));
        assert_eq!(z.reasoning, Wert::Bekannt(0));
        let z = tokenzaehler(&profil, &serde_json::json!({}));
        assert_eq!(z.input_uncached, Wert::Unbekannt);
    }

    #[test]
    fn subtrahiert_nur_bekannte_werte() {
        assert_eq!(
            subtrahiere(&Wert::Bekannt(10_u64), &Wert::Bekannt(3)),
            Wert::Bekannt(7)
        );
        assert_eq!(
            subtrahiere(&Wert::Bekannt(3_u64), &Wert::Bekannt(10)),
            Wert::Bekannt(0)
        );
        assert_eq!(
            subtrahiere(&Wert::Unbekannt, &Wert::Bekannt(3)),
            Wert::Unbekannt
        );
    }

    #[test]
    fn output_und_reasoning_reasoning_ist_anteil_von_output() {
        assert_eq!(
            output_und_reasoning(Wert::Bekannt(100_u64), Wert::Bekannt(30)),
            (Wert::Bekannt(100), Wert::Bekannt(30))
        );
        assert_eq!(
            output_und_reasoning(Wert::Bekannt(100_u64), Wert::Unbekannt),
            (Wert::Bekannt(100), Wert::Bekannt(0))
        );
        assert_eq!(
            output_und_reasoning(Wert::Unbekannt, Wert::Bekannt(30)),
            (Wert::Unbekannt, Wert::Bekannt(30))
        );
    }

    #[test]
    fn deepseek_zaehler_leitet_korrekt_ab() {
        let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
        let usage = serde_json::json!({
            "prompt_tokens": 1000,
            "prompt_cache_hit_tokens": 400,
            "prompt_cache_miss_tokens": 600,
            "completion_tokens": 200,
            "completion_tokens_details": {"reasoning_tokens": 50}
        });
        let zaehler = tokenzaehler(&profil, &usage);
        assert_eq!(zaehler.input_uncached, Wert::Bekannt(600));
        assert_eq!(zaehler.cache_read, Wert::Bekannt(400));
        assert_eq!(zaehler.cache_write, Wert::Bekannt(0));
        assert_eq!(zaehler.output, Wert::Bekannt(200));
        assert_eq!(zaehler.reasoning, Wert::Bekannt(50));
    }

    #[test]
    fn kimi_zaehler_leitet_korrekt_ab() {
        let profil = AnbieterProfil::kimi("kimi-k3.1-pro".to_owned());
        let usage = serde_json::json!({
            "prompt_tokens": 1000,
            "prompt_tokens_details": {"cached_tokens": 400, "cache_write_tokens": 100},
            "completion_tokens": 200,
            "completion_tokens_details": {"reasoning_tokens": 50}
        });
        let zaehler = tokenzaehler(&profil, &usage);
        assert_eq!(zaehler.input_uncached, Wert::Bekannt(500));
        assert_eq!(zaehler.cache_read, Wert::Bekannt(400));
        assert_eq!(zaehler.cache_write, Wert::Bekannt(100));
        assert_eq!(zaehler.output, Wert::Bekannt(200));
        assert_eq!(zaehler.reasoning, Wert::Bekannt(50));
    }
}

#[cfg(test)]
mod kimi_zaehler_tests {
    use super::super::zaehler::kimi_zaehler;
    use kalnor_protocol::Wert;
    use serde_json::json;

    #[test]
    fn fehlender_unterzaehler_in_vorhandenen_details_ist_null() {
        let usage = json!({
            "prompt_tokens": 396,
            "completion_tokens": 127,
            "completion_tokens_details": {"reasoning_tokens": 71},
            "prompt_tokens_details": {"cache_write_tokens": 256}
        });
        let z = kimi_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Bekannt(0));
        assert_eq!(z.cache_write, Wert::Bekannt(256));
        assert_eq!(z.input_uncached, Wert::Bekannt(140));
    }

    #[test]
    fn fehlende_details_bleiben_unbekannt() {
        let usage = json!({"prompt_tokens": 100, "completion_tokens": 5});
        let z = kimi_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Unbekannt);
        assert_eq!(z.input_uncached, Wert::Unbekannt);
    }
}

#[cfg(test)]
mod lokal_zaehler_tests {
    use super::super::zaehler::lokal_zaehler;
    use kalnor_protocol::Wert;
    use serde_json::json;

    #[test]
    fn cached_tokens_werden_als_cache_read_gezaehlt() {
        let usage = json!({
            "prompt_tokens": 100,
            "prompt_tokens_details": {"cached_tokens": 40},
            "completion_tokens": 50,
            "total_tokens": 150
        });
        let z = lokal_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Bekannt(40));
        assert_eq!(z.cache_write, Wert::Bekannt(0));
        assert_eq!(z.input_uncached, Wert::Bekannt(60));
        assert_eq!(z.output, Wert::Bekannt(50));
        assert_eq!(z.reasoning, Wert::Unbekannt);
    }

    #[test]
    fn fehlendes_details_objekt_bleibt_unbekannt() {
        let usage = json!({"prompt_tokens": 100, "completion_tokens": 50});
        let z = lokal_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Unbekannt);
        assert_eq!(z.input_uncached, Wert::Unbekannt);
        assert_eq!(z.cache_write, Wert::Bekannt(0));
        assert_eq!(z.reasoning, Wert::Unbekannt);
    }

    #[test]
    fn vorhandenes_details_objekt_mit_fehlendem_cached_ist_null() {
        let usage = json!({
            "prompt_tokens": 100,
            "prompt_tokens_details": {},
            "completion_tokens": 50
        });
        let z = lokal_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Bekannt(0));
        assert_eq!(z.input_uncached, Wert::Bekannt(100));
    }
}

#[cfg(test)]
mod bild_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use base64::Engine as _;
    use kalnor_protocol::RunId;
    use kalnor_runner::Abbruch;
    use serde_json::{Value, json};

    use super::super::nachrichten::user_nachricht;
    use super::super::{BildEingabe, ProviderLaufSpez, WerkzeugAusfuehrer, provider_lauf};
    use crate::client::ApiAntwort;
    use crate::client::ChatTransport;
    use crate::fehler::ProviderFehler;
    use crate::profil::AnbieterProfil;
    use crate::profil::Zugriff;
    use kalnor_ledger::SqliteLedger;
    use std::sync::Mutex;

    #[test]
    fn user_nachricht_baut_content_array_mit_data_uris_und_text() {
        assert_eq!(
            user_nachricht("nur text", &[]),
            json!({"role": "user", "content": "nur text"})
        );
        let bilder = vec![
            BildEingabe {
                mime: "image/png".to_owned(),
                daten: b"\x89PNG\r\n\x1a\n".to_vec(),
            },
            BildEingabe {
                mime: "image/jpeg".to_owned(),
                daten: b"\xff\xd8\xff".to_vec(),
            },
        ];
        let msg = user_nachricht("Was ist darauf?", &bilder);
        assert_eq!(msg["role"], "user");
        let teile = msg["content"].as_array().unwrap();
        assert_eq!(teile.len(), 3);
        assert_eq!(teile[0]["type"], "image_url");
        assert_eq!(
            teile[0]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );
        assert_eq!(teile[1]["type"], "image_url");
        assert_eq!(teile[1]["image_url"]["url"], "data:image/jpeg;base64,/9j/");
        assert_eq!(teile[2], json!({"type": "text", "text": "Was ist darauf?"}));
    }

    #[test]
    fn rohstrom_und_session_maskieren_base64_bilder() {
        let daten = b"\x89PNG\r\n\x1a\ntestbild".to_vec();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&daten);
        let maskiert = crate::rohstrom::maskiere_bilder_wert(&json!({
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}},
                {"type": "text", "text": "beschreibe"}
            ]
        }));
        let url = maskiert["content"][0]["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with("[bild:image/png,16B,sha256:"), "{url}");
        assert_eq!(url.len(), "[bild:image/png,16B,sha256:00000000]".len());
        assert!(!maskiert.to_string().contains(&b64));

        // End-to-End im Provider-Lauf mit Fake-Transport: Transport bekommt echtes Data-URI,
        // Rohstrom und Session-Datei nur die kompakte Kennung.
        struct FakeTransport(Mutex<Vec<Value>>);
        impl ChatTransport for FakeTransport {
            fn post_json(
                &self,
                _url: &str,
                _profil: &AnbieterProfil,
                _schluessel: &str,
                koerper: &Value,
            ) -> Result<ApiAntwort, ProviderFehler> {
                self.0.lock().unwrap().push(koerper.clone());
                Ok(ApiAntwort {
                    status: 200,
                    koerper: json!({
                        "id": "resp_1",
                        "model": "deepseek-flash",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 2}
                    }),
                    fehler_code: None,
                    fehler_text: String::new(),
                    retry_after: None,
                })
            }
        }
        struct KeinWerkzeug;
        impl WerkzeugAusfuehrer for KeinWerkzeug {
            fn ausfuehren(
                &mut self,
                _name: &str,
                _argumente: &Value,
                _frist: Duration,
                _abbruch: &Abbruch,
            ) -> Result<crate::werkzeug_kind::WerkzeugErgebnis, ProviderFehler> {
                unreachable!()
            }
            fn beenden(&mut self, _frist: Duration) -> Result<(), ProviderFehler> {
                Ok(())
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let ledger = Arc::new(SqliteLedger::oeffnen(tmp.path().join("ledger.sqlite")).unwrap());
        let run_id = RunId::parse("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        let mut spez = ProviderLaufSpez::neu(
            run_id.clone(),
            tmp.path().join("kalnor"),
            "Was siehst du?".to_owned(),
            AnbieterProfil::deepseek("deepseek-flash".to_owned()),
            "sk-test".to_owned(),
            tmp.path().to_path_buf(),
        );
        spez.zugriff = Zugriff::Kein;
        spez.rohstrom_verzeichnis = Some(tmp.path().join("roh"));
        spez.sitzungs_verzeichnis = Some(tmp.path().join("sessions"));
        spez.bilder = vec![BildEingabe {
            mime: "image/png".to_owned(),
            daten: daten.clone(),
        }];

        let transport = Arc::new(FakeTransport(Mutex::new(Vec::new())));
        let abbruch = Abbruch::neu();
        let _ergebnis = provider_lauf(
            &ledger,
            &spez,
            transport.clone(),
            |_| Ok(KeinWerkzeug),
            &abbruch,
        )
        .unwrap();

        // Request an Transport enthaelt die volle Base64-Data-URI.
        let reqs = transport.0.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0]["messages"][1]["content"][0]["image_url"]["url"],
            format!("data:image/png;base64,{b64}")
        );

        // Session-Datei enthaelt kein Base64, sondern die kompakte Kennung.
        let sess_dateien: Vec<_> = std::fs::read_dir(tmp.path().join("sessions"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(sess_dateien.len(), 1);
        let sess_text = std::fs::read_to_string(&sess_dateien[0]).unwrap();
        assert!(!sess_text.contains(&b64), "{sess_text}");
        assert!(
            sess_text.contains("[bild:image/png,16B,sha256:"),
            "{sess_text}"
        );

        // Rohstrom enthaelt kein Base64, sondern die kompakte Kennung.
        let roh_bytes = std::fs::read(
            tmp.path()
                .join("roh")
                .join(format!("{run_id}.provider.zst")),
        )
        .unwrap();
        let roh_text = String::from_utf8(zstd::decode_all(&roh_bytes[..]).unwrap()).unwrap();
        assert!(!roh_text.contains(&b64), "{roh_text}");
        assert!(
            roh_text.contains("[bild:image/png,16B,sha256:"),
            "{roh_text}"
        );
    }

    #[test]
    fn kompaktes_lokal_profil_und_ui_gating_und_reasoning_off() {
        use super::super::ProviderLaufSpez;
        use super::super::nachrichten::{anfrage_koerper, baue_tools, prompt_ist_ui_relevant};
        use super::super::pruefung::erlaubte_werkzeug_namen;
        use crate::profil::Zugriff;
        use kalnor_protocol::RunId;
        use serde_json::json;
        use std::path::PathBuf;

        let make_spez = |profil: AnbieterProfil, zugriff: Zugriff| {
            let mut s = ProviderLaufSpez::neu(
                RunId::parse("run_cccccccccccccccccccccccccccccccc").unwrap(),
                PathBuf::from("/tmp"),
                "prompt".to_owned(),
                profil,
                String::new(),
                PathBuf::from("/tmp"),
            );
            s.zugriff = zugriff;
            s
        };

        let lesen_namen = erlaubte_werkzeug_namen(&baue_tools(&make_spez(
            AnbieterProfil::lokal("qwen3-coder:30b".to_owned()),
            Zugriff::Lesen,
        )));
        assert_eq!(lesen_namen, vec!["find_files", "read_file", "search"]);

        let schreiben_namen = erlaubte_werkzeug_namen(&baue_tools(&make_spez(
            AnbieterProfil::lokal("qwen3-coder:30b".to_owned()),
            Zugriff::Schreiben,
        )));
        assert_eq!(
            schreiben_namen,
            vec![
                "find_files",
                "read_file",
                "replace_file",
                "search",
                "write_file"
            ]
        );

        let exec_namen = erlaubte_werkzeug_namen(&baue_tools(&make_spez(
            AnbieterProfil::lokal("qwen3-coder:30b".to_owned()),
            Zugriff::Ausfuehren,
        )));
        assert_eq!(
            exec_namen,
            vec!["execute_command", "read_file", "replace_file", "write_file"]
        );

        let cloud_namen = erlaubte_werkzeug_namen(&baue_tools(&make_spez(
            AnbieterProfil::deepseek("deepseek-chat".to_owned()),
            Zugriff::Ausfuehren,
        )));
        assert!(cloud_namen.contains(&"update_plan".to_owned()));
        assert!(cloud_namen.contains(&"repo_map".to_owned()));
        assert!(cloud_namen.contains(&"list_directory".to_owned()));

        assert!(prompt_ist_ui_relevant("Fix the button layout in CSS"));
        assert!(!prompt_ist_ui_relevant(
            "Parse invoices.csv and write summary.json"
        ));

        let mut ollama = AnbieterProfil::lokal("qwen3.6:35b-a3b".to_owned());
        ollama.reasoning_effort = Some("off".to_owned());
        let body_ollama = anfrage_koerper(&ollama, &[], &json!([]), None);
        assert_eq!(body_ollama["reasoning_effort"], "none");
        assert!(body_ollama.get("chat_template_kwargs").is_none());

        let mut llama = AnbieterProfil::lokal_server(
            "m.gguf".to_owned(),
            "llama",
            "llamacpp",
            "http://127.0.0.1:8091/v1".to_owned(),
        );
        llama.reasoning_effort = Some("off".to_owned());
        let body_llama = anfrage_koerper(&llama, &[], &json!([]), None);
        assert_eq!(body_llama["reasoning_effort"], "none");
        assert_eq!(body_llama["chat_template_kwargs"]["enable_thinking"], false);
    }

    #[test]
    fn anti_lie_gate_und_halluziniertes_werkzeug_wie_praxistest_2() {
        use super::super::{ProviderLaufSpez, provider_lauf};
        use crate::WerkzeugAusfuehrer;
        use crate::client::{ApiAntwort, ChatTransport};
        use crate::fehler::ProviderFehler;
        use crate::profil::Zugriff;
        use kalnor_ledger::{EventStore, SqliteLedger};
        use kalnor_protocol::{Payload, RunId};
        use kalnor_runner::Abbruch;
        use serde_json::{Value, json};
        use std::collections::HashSet;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        struct FakeAntwortTransport(Mutex<Vec<Value>>);
        impl ChatTransport for FakeAntwortTransport {
            fn post_json(
                &self,
                _url: &str,
                _profil: &AnbieterProfil,
                _schluessel: &str,
                _koerper: &Value,
            ) -> Result<ApiAntwort, ProviderFehler> {
                let mut rest = self.0.lock().unwrap();
                let body = rest.remove(0);
                Ok(ApiAntwort {
                    status: 200,
                    koerper: body,
                    fehler_code: None,
                    fehler_text: String::new(),
                    retry_after: None,
                })
            }
        }

        struct FakeFsWerkzeug(Mutex<HashSet<String>>);
        impl WerkzeugAusfuehrer for FakeFsWerkzeug {
            fn ausfuehren(
                &mut self,
                name: &str,
                argumente: &Value,
                _timeout: Duration,
                _abbruch: &Abbruch,
            ) -> Result<crate::werkzeug_kind::WerkzeugErgebnis, ProviderFehler> {
                let pfad = argumente
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mut dateien = self.0.lock().unwrap();
                match name {
                    "write_file" => {
                        dateien.insert(pfad.to_owned());
                        Ok(crate::werkzeug_kind::WerkzeugErgebnis {
                            inhalt: format!("file written: {pfad}"),
                            fehler: None,
                            exit_code: Some(0),
                        })
                    }
                    "read_file" => {
                        if dateien.contains(pfad) {
                            Ok(crate::werkzeug_kind::WerkzeugErgebnis {
                                inhalt: "ok".to_owned(),
                                fehler: None,
                                exit_code: Some(0),
                            })
                        } else {
                            Ok(crate::werkzeug_kind::WerkzeugErgebnis {
                                inhalt: String::new(),
                                fehler: Some("not found".to_owned()),
                                exit_code: Some(1),
                            })
                        }
                    }
                    other => Ok(crate::werkzeug_kind::WerkzeugErgebnis {
                        inhalt: String::new(),
                        fehler: Some(format!("unexpected tool: {other}")),
                        exit_code: Some(1),
                    }),
                }
            }
            fn beenden(&mut self, _frist: Duration) -> Result<(), ProviderFehler> {
                Ok(())
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let ledger = Arc::new(SqliteLedger::oeffnen(tmp.path().join("ledger.sqlite")).unwrap());
        let run_id = RunId::parse("run_dddddddddddddddddddddddddddddddd").unwrap();
        let mut spez = ProviderLaufSpez::neu(
            run_id.clone(),
            tmp.path().to_path_buf(),
            "Read invoices.csv and create summary.json and summary.csv".to_owned(),
            AnbieterProfil::lokal("qwen3-coder:30b".to_owned()),
            String::new(),
            tmp.path().to_path_buf(),
        );
        spez.zugriff = Zugriff::Schreiben;
        spez.max_runden = 6;

        let transport = Arc::new(FakeAntwortTransport(Mutex::new(vec![
            json!({
                "id": "1",
                "model": "qwen3-coder:30b",
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": "c1",
                            "type": "function",
                            "function": {"name": "chmod", "arguments": "{\"path\":\"run.sh\"}"}
                        }]
                    }
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            }),
            json!({
                "id": "2",
                "model": "qwen3-coder:30b",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {
                        "role": "assistant",
                        "content": "Done! summary.json and summary.csv created."
                    }
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            }),
            json!({
                "id": "3",
                "model": "qwen3-coder:30b",
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [
                            {
                                "id": "c2",
                                "type": "function",
                                "function": {"name": "write_file", "arguments": "{\"path\":\"summary.json\",\"content\":\"{}\"}"}
                            },
                            {
                                "id": "c3",
                                "type": "function",
                                "function": {"name": "write_file", "arguments": "{\"path\":\"summary.csv\",\"content\":\"a,b\\n\"}"}
                            }
                        ]
                    }
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            }),
            json!({
                "id": "4",
                "model": "qwen3-coder:30b",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {
                        "role": "assistant",
                        "content": "Both files are now written."
                    }
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            }),
        ])));
        let abbruch = Abbruch::neu();
        let erg = provider_lauf(
            &ledger,
            &spez,
            transport,
            |_| Ok(FakeFsWerkzeug(Mutex::new(HashSet::new()))),
            &abbruch,
        )
        .unwrap();
        assert_eq!(
            erg.beendet.status,
            kalnor_protocol::ereignis::LaufEndStatus::Completed
        );
        let events = ledger.ereignisse(&run_id).unwrap();
        let tool_err = events
            .iter()
            .find_map(|e| match &e.payload {
                Payload::ToolResult(r) if r.call_id == "c1" => Some(r.output.as_str()),
                _ => None,
            })
            .expect("chmod tool error");
        assert!(
            tool_err.contains("Shell execution is unavailable"),
            "{tool_err}"
        );
        assert!(tool_err.contains("write_file"), "{tool_err}");
        let final_text = events
            .iter()
            .rev()
            .find_map(|e| match &e.payload {
                Payload::AssistantText(t) => Some(t.text.as_str()),
                _ => None,
            })
            .expect("final answer");
        assert!(
            !final_text.contains("Kalnor verification warning"),
            "{final_text}"
        );

        let run_id_2 = RunId::parse("run_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee").unwrap();
        spez.run_id = run_id_2.clone();
        let transport_2 = Arc::new(FakeAntwortTransport(Mutex::new(vec![
            json!({
                "id": "1",
                "model": "qwen3-coder:30b",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "Done!"}
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            }),
            json!({
                "id": "2",
                "model": "qwen3-coder:30b",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "Still cannot create them."}
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            }),
        ])));
        let _ = provider_lauf(
            &ledger,
            &spez,
            transport_2,
            |_| Ok(FakeFsWerkzeug(Mutex::new(HashSet::new()))),
            &abbruch,
        )
        .unwrap();
        let events_2 = ledger.ereignisse(&run_id_2).unwrap();
        let warn_text = events_2
            .iter()
            .rev()
            .find_map(|e| match &e.payload {
                Payload::AssistantText(t) => Some(t.text.as_str()),
                _ => None,
            })
            .expect("final warning answer");
        assert!(
            warn_text.contains("Kalnor verification warning"),
            "{warn_text}"
        );
        assert!(warn_text.contains("summary.json"), "{warn_text}");
        assert!(warn_text.contains("summary.csv"), "{warn_text}");
    }
}
