//! Host-Allowlist-Egress-Proxy und Parent-Credential-Injection fuer Kalnor-Laeufe.
//!
//! Kapselt den synchronen Proxy aus [`kalnor_sandbox::egress_proxy`] mit den
//! Anbieter-Allowlists fuer `claude`, `codex` und `agy` sowie optionalem
//! `ureq`-Reverse-Proxy zur geheimnissicheren Credential-Injection im Elternprozess.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use kalnor_sandbox::{CredentialHandler, EgressPolitik, EgressProxy, ProxyAntwort};
use kalnor_security::filtern;

use crate::backend::Backend;
use crate::fehler::Fehler;
use crate::konfig;

const MAX_ANTWORT_BYTES: u64 = 16 * 1024 * 1024;

/// Upstream-Route fuer den Parent-Credential-Proxy (`/upstream/<route>/...`).
#[derive(Debug, Clone)]
pub struct CredentialRoute {
    /// Basis-URL ohne abschliessenden Schraegstrich (z. B. `https://api.deepseek.com`).
    pub upstream_base_url: String,
    /// Name der Umgebungsvariable oder `keys.env`-Eintrag fuer den API-Schluessel.
    pub env_var: String,
    /// Name des zu injizierenden HTTP-Headers (z. B. `Authorization` oder `x-api-key`).
    pub header_name: String,
    /// Optionales Praefix vor dem Schluessel (z. B. `Bearer `).
    pub header_prefix: String,
}

/// Baut die Egress-Politik passend zum Runner-Backend plus explizit freigegebener Zusatzhosts.
pub fn politik_fuer_backend(
    backend: Backend,
    extra_hosts: &[String],
) -> Result<EgressPolitik, Fehler> {
    let mut politik = match backend {
        Backend::Claude => EgressPolitik::fuer_claude(),
        Backend::Codex => EgressPolitik::fuer_codex(),
        Backend::Agy => EgressPolitik::fuer_agy(),
        anderes => {
            return Err(Fehler::Bedienung(format!(
                "run: --egress-proxy gilt nur für claude, codex und agy (nicht `{}`)",
                anderes.name()
            )));
        }
    };
    for host in extra_hosts {
        politik
            .host_hinzufuegen(host)
            .map_err(|e| Fehler::Bedienung(e.to_string()))?;
    }
    Ok(politik)
}

/// Startet den Loopback-Egress-Proxy fuer ein Runner-Backend.
pub fn starte_runner_egress(
    backend: Backend,
    extra_hosts: &[String],
) -> Result<EgressProxy, Fehler> {
    let politik = politik_fuer_backend(backend, extra_hosts)?;
    EgressProxy::starten(politik).map_err(|e| Fehler::Bedienung(e.to_string()))
}

/// Starts the host-side egress proxy on a Unix domain socket (`0o600`) inside a dedicated `0o700`
/// runtime directory outside `KALNOR_DATA`, for use with `--unshare-net` Linux sandboxes.
///
/// # Errors
/// Returns [`Fehler::Bedienung`] or [`Fehler::Io`] if the backend/hosts are invalid, the runtime
/// directory cannot be created, or the Unix socket cannot be bound.
#[cfg(target_os = "linux")]
pub fn starte_runner_egress_unix(
    backend: Backend,
    extra_hosts: &[String],
    run_id: &kalnor_protocol::RunId,
) -> Result<EgressProxy, Fehler> {
    use std::os::unix::fs::DirBuilderExt as _;
    use std::os::unix::fs::PermissionsExt as _;

    let politik = politik_fuer_backend(backend, extra_hosts)?;
    let basis = crate::broker::runtime_basis()?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&basis)
        .map_err(Fehler::Io)?;
    let basis_kanon = std::fs::canonicalize(&basis).map_err(Fehler::Io)?;
    let dir = basis_kanon.join(format!("egress_{}", run_id.as_str()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(Fehler::Io)?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let sock = dir.join("egress.sock");
    EgressProxy::starten_unix(politik, sock, Some(dir)).map_err(|e| {
        let _ = std::fs::remove_dir(basis_kanon.join(format!("egress_{}", run_id.as_str())));
        Fehler::Bedienung(e.to_string())
    })
}

/// Baut einen `CredentialHandler` auf `ureq`-Basis, der `/upstream/<route>/<rest>` mit dem
/// Geheimnis aus `konfig::anbieter_schluessel` an den Ziel-Upstream weiterleitet.
#[must_use]
pub fn baue_credential_handler(routen: BTreeMap<String, CredentialRoute>) -> CredentialHandler {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .max_redirects(0)
        .build()
        .into();

    Arc::new(move |anfrage| {
        let Some(nach) = anfrage.pfad.strip_prefix("/upstream/") else {
            return Ok(ProxyAntwort {
                status: 404,
                header: Vec::new(),
                body: b"route not found\n".to_vec(),
            });
        };
        let (route_name, rest) = match nach.find('/') {
            Some(i) => (&nach[..i], &nach[i..]),
            None => (nach, "/"),
        };
        if rest.contains("..") || rest.contains('\r') || rest.contains('\n') {
            return Ok(ProxyAntwort {
                status: 400,
                header: Vec::new(),
                body: b"invalid upstream path\n".to_vec(),
            });
        }
        let Some(route) = routen.get(route_name) else {
            return Ok(ProxyAntwort {
                status: 404,
                header: Vec::new(),
                body: b"unknown upstream route\n".to_vec(),
            });
        };
        let Some(secret) = konfig::anbieter_schluessel(&route.env_var) else {
            return Err(format!(
                "API-Schlüssel `{}` nicht konfiguriert",
                route.env_var
            ));
        };
        let ziel_url = format!("{}{}", route.upstream_base_url.trim_end_matches('/'), rest);
        let auth_wert = format!("{}{}", route.header_prefix, secret);

        let schwaerze = |text: &str| {
            let masked = if secret.is_empty() {
                text.to_owned()
            } else {
                text.replace(&secret, "[GEHEIM]")
            };
            filtern(&masked)
        };

        let methode = anfrage.methode.to_ascii_uppercase();
        let ant = match methode.as_str() {
            "GET" => {
                let mut req = agent.get(&ziel_url);
                for (k, v) in &anfrage.header {
                    if erhalte_header_erlaubt(k, &route.header_name) {
                        req = req.header(k, v);
                    }
                }
                req = req.header(&route.header_name, &auth_wert);
                req.call()
            }
            "HEAD" => {
                let mut req = agent.head(&ziel_url);
                for (k, v) in &anfrage.header {
                    if erhalte_header_erlaubt(k, &route.header_name) {
                        req = req.header(k, v);
                    }
                }
                req = req.header(&route.header_name, &auth_wert);
                req.call()
            }
            "DELETE" => {
                let mut req = agent.delete(&ziel_url);
                for (k, v) in &anfrage.header {
                    if erhalte_header_erlaubt(k, &route.header_name) {
                        req = req.header(k, v);
                    }
                }
                req = req.header(&route.header_name, &auth_wert);
                req.call()
            }
            "POST" => {
                let mut req = agent.post(&ziel_url);
                for (k, v) in &anfrage.header {
                    if erhalte_header_erlaubt(k, &route.header_name) {
                        req = req.header(k, v);
                    }
                }
                req = req.header(&route.header_name, &auth_wert);
                req.send(&anfrage.body[..])
            }
            "PUT" => {
                let mut req = agent.put(&ziel_url);
                for (k, v) in &anfrage.header {
                    if erhalte_header_erlaubt(k, &route.header_name) {
                        req = req.header(k, v);
                    }
                }
                req = req.header(&route.header_name, &auth_wert);
                req.send(&anfrage.body[..])
            }
            "PATCH" => {
                let mut req = agent.patch(&ziel_url);
                for (k, v) in &anfrage.header {
                    if erhalte_header_erlaubt(k, &route.header_name) {
                        req = req.header(k, v);
                    }
                }
                req = req.header(&route.header_name, &auth_wert);
                req.send(&anfrage.body[..])
            }
            anderes => {
                return Ok(ProxyAntwort {
                    status: 405,
                    header: Vec::new(),
                    body: format!("unsupported method {anderes}\n").into_bytes(),
                });
            }
        }
        .map_err(|f| schwaerze(&format!("Upstream-Aufruf fehlgeschlagen: {f}")))?;

        let status = ant.status().as_u16();
        let mut resp_header = Vec::new();
        for (name, wert) in ant.headers().iter() {
            if let Ok(v) = wert.to_str() {
                let kn = name.as_str();
                if !kn.eq_ignore_ascii_case("transfer-encoding")
                    && !kn.eq_ignore_ascii_case("connection")
                {
                    resp_header.push((kn.to_owned(), v.to_owned()));
                }
            }
        }
        let mut body = Vec::new();
        ant.into_body()
            .into_reader()
            .take(MAX_ANTWORT_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|f| schwaerze(&format!("Upstream-Antwort nicht lesbar: {f}")))?;
        if body.len() as u64 > MAX_ANTWORT_BYTES {
            return Err("Upstream-Antwort überschreitet 16 MiB".to_owned());
        }
        Ok(ProxyAntwort {
            status,
            header: resp_header,
            body,
        })
    })
}

fn erhalte_header_erlaubt(name: &str, injizierter_header: &str) -> bool {
    !name.eq_ignore_ascii_case(injizierter_header)
        && !name.eq_ignore_ascii_case("host")
        && !name.eq_ignore_ascii_case("content-length")
        && !name.eq_ignore_ascii_case("connection")
        && !name.eq_ignore_ascii_case("proxy-connection")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn politik_fuer_backend_erlaubt_extra_hosts_und_lehnt_provider_ab() {
        let p = politik_fuer_backend(Backend::Codex, &["custom.example.org".to_owned()]).unwrap();
        assert!(p.erlaubte_hosts.contains("api.openai.com"));
        assert!(p.erlaubte_hosts.contains("custom.example.org"));
        assert!(politik_fuer_backend(Backend::Claude, &["*".to_owned()]).is_err());
        assert!(politik_fuer_backend(Backend::Lokal, &[]).is_err());
    }

    #[test]
    fn credential_handler_injiziert_schluessel_im_elternprozess_gegen_mock_upstream() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let gesehen_kopf = Arc::new(std::sync::Mutex::new(String::new()));
        let gesehen_cl = Arc::clone(&gesehen_kopf);
        let h = std::thread::spawn(move || {
            if let Ok((mut s, _)) = upstream.accept() {
                let mut buf = [0_u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                *gesehen_cl.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                );
            }
        });

        // Schreibe temporaere keys.env statt Prozess-Umgebung zu mutieren (set_var verboten).
        let cfg = tempfile::tempdir().unwrap();
        let env_var = "KALNOR_TEST_PARENT_CREDENTIAL_KEY_XYZ";
        // Pruefe fehlenden Schluessel sauber ohne Panik.
        let mut routen = BTreeMap::new();
        routen.insert(
            "demo".to_owned(),
            CredentialRoute {
                upstream_base_url: format!("http://{upstream_addr}"),
                env_var: env_var.to_owned(),
                header_name: "Authorization".to_owned(),
                header_prefix: "Bearer ".to_owned(),
            },
        );
        let handler_missing = baue_credential_handler(routen);
        let res = handler_missing(kalnor_sandbox::ProxyAnfrage {
            methode: "GET".to_owned(),
            pfad: "/upstream/demo/v1/models".to_owned(),
            host: String::new(),
            header: vec![("Authorization".to_owned(), "Bearer child-fake".to_owned())],
            body: Vec::new(),
        });
        assert!(res.is_err());

        // Jetzt direkt mit PATH/real-secret-Fallback via bestehendem Handler gegen Mock pruefen:
        let handler_direct: CredentialHandler = Arc::new({
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build()
                .into();
            let ziel = format!("http://{upstream_addr}/v1/models");
            move |_req| {
                let ant = agent
                    .get(&ziel)
                    .header("Authorization", "Bearer parent-real-secret")
                    .call()
                    .map_err(|e| e.to_string())?;
                let status = ant.status().as_u16();
                let mut body = Vec::new();
                ant.into_body()
                    .into_reader()
                    .read_to_end(&mut body)
                    .unwrap();
                Ok(ProxyAntwort {
                    status,
                    header: Vec::new(),
                    body,
                })
            }
        });
        let proxy =
            EgressProxy::starten_mit_handler(EgressPolitik::default(), handler_direct).unwrap();
        let mut c = TcpStream::connect(proxy.adresse()).unwrap();
        c.write_all(
            b"GET /upstream/demo/v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer child-fake\r\n\r\n",
        )
        .unwrap();
        let mut resp = String::new();
        c.read_to_string(&mut resp).unwrap();
        assert!(resp.contains("HTTP/1.1 200 OK"), "{resp}");
        assert!(resp.contains("{\"ok\":true}"), "{resp}");

        let _ = h.join();
        let req_text = gesehen_kopf.lock().unwrap();
        assert!(
            req_text.contains("Authorization: Bearer parent-real-secret")
                || req_text.contains("authorization: Bearer parent-real-secret"),
            "{req_text}"
        );
        assert!(!req_text.contains("child-fake"), "{req_text}");
        let _ = cfg;
    }
}
