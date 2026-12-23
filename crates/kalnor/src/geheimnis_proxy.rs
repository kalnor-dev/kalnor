//! Isolierter D-Bus-Secret-Service-Proxy fuer Antigravity (`agy`) unter Linux.
//!
//! `agy` liest und speichert sein OAuth-Token ueber `org.freedesktop.secrets` auf
//! dem Session-Bus. Der Host-Session-Bus darf nicht in die Sandbox (`bwrap`), weil
//! dort auch fremde Dienste (KWallet mit allen Schluesseln, KWin, Portale) liegen.
//!
//! Dieser Proxy startet einen privaten, leeren `dbus-daemon` ohne Service-Aktivierung,
//! exportiert dort eine virtuelle, streng auf die Antigravity-Attribute gefilterte
//! `org.freedesktop.Secret.*`-Implementierung aus einem reinen In-Memory-Store und
//! uebergibt der Sandbox ausschliesslich den Socket-Ordner (`bus`).

use std::collections::BTreeMap;

/// Laenge einer Unix-Socket-Adresse (`sun_path`) unter Linux minus Reserve.
pub const SOCKET_PFAD_MAX: usize = 100;

/// Allowlist-Attribut `service` fuer Antigravity im Secret Service.
pub const AGY_ATTR_SERVICE: &str = "gemini";

/// Allowlist-Attribut `username` fuer Antigravity im Secret Service.
pub const AGY_ATTR_USERNAME: &str = "antigravity";

/// Ein Eintrag fuer den In-Memory-Store des Secret-Service-Proxys.
#[derive(Clone, PartialEq, Eq)]
pub struct GeheimnisEintrag {
    /// Anzeigename des Secret-Service-Eintrags.
    pub label: String,
    /// Suchattribute des Eintrags (z. B. `service`, `username`).
    pub attributes: BTreeMap<String, String>,
    /// Roher Geheimniswert (wird in `Debug` geschwärzt).
    pub secret: Vec<u8>,
    /// MIME-Inhaltstyp des Geheimniswerts.
    pub content_type: String,
}

impl std::fmt::Debug for GeheimnisEintrag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeheimnisEintrag")
            .field("label", &self.label)
            .field("attributes", &self.attributes)
            .field("secret", &"[REDACTED]")
            .field("content_type", &self.content_type)
            .finish()
    }
}

impl GeheimnisEintrag {
    /// Baut einen Eintrag mit exakt den allowlisteten Antigravity-Attributen.
    #[must_use]
    pub fn fuer_agy(secret: Vec<u8>) -> Self {
        Self {
            label: "antigravity".to_owned(),
            attributes: BTreeMap::from([
                ("service".to_owned(), AGY_ATTR_SERVICE.to_owned()),
                ("username".to_owned(), AGY_ATTR_USERNAME.to_owned()),
            ]),
            secret,
            content_type: "text/plain".to_owned(),
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::io::Write as _;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use rustix::fs::{AtFlags, CWD, Mode, OFlags, fchmod, fstat, mkdirat, openat, unlinkat};
    use zbus::object_server::SignalEmitter;
    use zbus::{Connection, ObjectPath, OwnedObjectPath, OwnedVariant, Str, Variant, interface};

    use super::{AGY_ATTR_SERVICE, AGY_ATTR_USERNAME, GeheimnisEintrag, SOCKET_PFAD_MAX};
    use crate::fehler::Fehler;

    const BUS_NAME: &str = "org.freedesktop.secrets";
    const SERVICE_PFAD: &str = "/org/freedesktop/secrets";
    const COLLECTION_PFAD: &str = "/org/freedesktop/secrets/collection/agy";
    const DEFAULT_ALIAS_PFAD: &str = "/org/freedesktop/secrets/aliases/default";
    const SESSION_PRAEFIX: &str = "/org/freedesktop/secrets/session";
    const DAEMON_START_FRIST: Duration = Duration::from_secs(5);
    const DAEMON_POLL: Duration = Duration::from_millis(20);

    static INSTANZ_ZAEHLER: AtomicU64 = AtomicU64::new(0);

    #[derive(Clone, serde::Serialize, serde::Deserialize, zbus::zvariant::Type)]
    struct DbusSecret {
        session: OwnedObjectPath,
        parameters: Vec<u8>,
        value: Vec<u8>,
        content_type: String,
    }

    impl std::fmt::Debug for DbusSecret {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("DbusSecret")
                .field("session", &self.session)
                .field("parameters", &self.parameters)
                .field("value", &"[REDACTED]")
                .field("content_type", &self.content_type)
                .finish()
        }
    }

    #[derive(Debug, Clone)]
    struct VirtuellesItem {
        pfad: OwnedObjectPath,
        label: String,
        attributes: HashMap<String, String>,
        secret: Vec<u8>,
        content_type: String,
        created: u64,
        modified: u64,
    }

    struct ProxyZustand {
        items: Vec<VirtuellesItem>,
        sessions: HashSet<String>,
        naechste_session: u64,
        naechstes_item: u64,
    }

    impl ProxyZustand {
        fn aus_eintraegen(eintraege: Vec<GeheimnisEintrag>) -> Self {
            let jetzt = unix_sekunden();
            let mut items = Vec::new();
            for (idx, eintrag) in eintraege.into_iter().enumerate() {
                if !erlaubte_attribute(eintrag.attributes.iter()) {
                    continue;
                }
                let pfad_text = format!("{COLLECTION_PFAD}/i{idx}");
                if let Ok(pfad) = OwnedObjectPath::try_from(pfad_text) {
                    items.push(VirtuellesItem {
                        pfad,
                        label: eintrag.label,
                        attributes: eintrag.attributes.into_iter().collect(),
                        secret: eintrag.secret,
                        content_type: if eintrag.content_type.is_empty() {
                            "text/plain".to_owned()
                        } else {
                            eintrag.content_type
                        },
                        created: jetzt,
                        modified: jetzt,
                    });
                }
            }
            let naechstes_item = items.len() as u64;
            Self {
                items,
                sessions: HashSet::new(),
                naechste_session: 0,
                naechstes_item,
            }
        }
    }

    fn unix_sekunden() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    fn erlaubte_attribute<'a>(eintraege: impl Iterator<Item = (&'a String, &'a String)>) -> bool {
        let mut hat_service = false;
        let mut hat_username = false;
        let mut anzahl = 0usize;
        for (k, v) in eintraege {
            anzahl += 1;
            if k == "service" && v == AGY_ATTR_SERVICE {
                hat_service = true;
            } else if k == "username" && v == AGY_ATTR_USERNAME {
                hat_username = true;
            } else {
                return false;
            }
        }
        anzahl == 2 && hat_service && hat_username
    }

    fn fdo_invalid(msg: &str) -> zbus::fdo::Error {
        zbus::fdo::Error::InvalidArgs(msg.to_owned())
    }

    fn fdo_denied(msg: &str) -> zbus::fdo::Error {
        zbus::fdo::Error::AccessDenied(msg.to_owned())
    }

    struct SecretService {
        zustand: Arc<Mutex<ProxyZustand>>,
    }

    #[interface(name = "org.freedesktop.Secret.Service")]
    impl SecretService {
        async fn open_session(
            &self,
            algorithm: &str,
            _input: Variant<'_>,
            #[zbus(connection)] conn: &Connection,
        ) -> zbus::fdo::Result<(OwnedVariant, OwnedObjectPath)> {
            if algorithm != "plain" {
                return Err(zbus::fdo::Error::NotSupported(format!(
                    "algorithm not supported: {algorithm}"
                )));
            }
            let pfad = {
                let mut z = self
                    .zustand
                    .lock()
                    .map_err(|_| zbus::fdo::Error::Failed("state lock".to_owned()))?;
                let nr = z.naechste_session;
                z.naechste_session += 1;
                let text = format!("{SESSION_PRAEFIX}/s{nr}");
                let pfad = OwnedObjectPath::try_from(text.clone())
                    .map_err(|_| zbus::fdo::Error::Failed("invalid session path".to_owned()))?;
                z.sessions.insert(text);
                pfad
            };
            conn.object_server()
                .at(
                    pfad.as_ref(),
                    SecretSession {
                        pfad: pfad.to_string(),
                        zustand: Arc::clone(&self.zustand),
                    },
                )
                .await
                .map_err(|e| zbus::fdo::Error::Failed(format!("session export: {e}")))?;
            let aus = OwnedVariant::from(Str::from(""));
            Ok((aus, pfad))
        }

        async fn create_collection(
            &self,
            _properties: HashMap<String, OwnedVariant>,
            _alias: &str,
        ) -> zbus::fdo::Result<(OwnedObjectPath, OwnedObjectPath)> {
            Err(fdo_denied("create collection denied"))
        }

        async fn search_items(
            &self,
            attributes: HashMap<String, String>,
        ) -> zbus::fdo::Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)> {
            if !erlaubte_attribute(attributes.iter()) {
                return Ok((Vec::new(), Vec::new()));
            }
            let z = self
                .zustand
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("state lock".to_owned()))?;
            let pfade: Vec<OwnedObjectPath> = z
                .items
                .iter()
                .filter(|item| item.attributes == attributes)
                .map(|item| item.pfad.clone())
                .collect();
            Ok((pfade, Vec::new()))
        }

        async fn unlock(
            &self,
            objects: Vec<ObjectPath<'_>>,
        ) -> zbus::fdo::Result<(Vec<OwnedObjectPath>, OwnedObjectPath)> {
            let z = self
                .zustand
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("state lock".to_owned()))?;
            let unlocked = objects
                .into_iter()
                .filter(|p| {
                    let s = p.as_str();
                    s == COLLECTION_PFAD
                        || s == DEFAULT_ALIAS_PFAD
                        || z.items.iter().any(|item| item.pfad.as_str() == s)
                })
                .map(OwnedObjectPath::from)
                .collect();
            let prompt = OwnedObjectPath::try_from("/")
                .map_err(|_| zbus::fdo::Error::Failed("root path".to_owned()))?;
            Ok((unlocked, prompt))
        }

        async fn lock(
            &self,
            _objects: Vec<ObjectPath<'_>>,
        ) -> zbus::fdo::Result<(Vec<OwnedObjectPath>, OwnedObjectPath)> {
            let prompt = OwnedObjectPath::try_from("/")
                .map_err(|_| zbus::fdo::Error::Failed("root path".to_owned()))?;
            Ok((Vec::new(), prompt))
        }

        async fn get_secrets(
            &self,
            items: Vec<ObjectPath<'_>>,
            session: ObjectPath<'_>,
        ) -> zbus::fdo::Result<HashMap<OwnedObjectPath, DbusSecret>> {
            let z = self
                .zustand
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("state lock".to_owned()))?;
            if !z.sessions.contains(session.as_str()) {
                return Err(fdo_invalid("invalid session"));
            }
            let mut ergebnis = HashMap::new();
            for item_pfad in items {
                let Some(item) = z
                    .items
                    .iter()
                    .find(|e| e.pfad.as_str() == item_pfad.as_str())
                else {
                    return Err(fdo_invalid("unknown item"));
                };
                ergebnis.insert(
                    item.pfad.clone(),
                    DbusSecret {
                        session: OwnedObjectPath::from(session.clone()),
                        parameters: Vec::new(),
                        value: item.secret.clone(),
                        content_type: item.content_type.clone(),
                    },
                );
            }
            Ok(ergebnis)
        }

        async fn read_alias(&self, name: &str) -> zbus::fdo::Result<OwnedObjectPath> {
            let ziel = if name == "default" {
                COLLECTION_PFAD
            } else {
                "/"
            };
            OwnedObjectPath::try_from(ziel)
                .map_err(|_| zbus::fdo::Error::Failed("alias path".to_owned()))
        }

        async fn set_alias(
            &self,
            _name: &str,
            _collection: ObjectPath<'_>,
        ) -> zbus::fdo::Result<()> {
            Err(fdo_denied("set alias denied"))
        }

        #[zbus(property)]
        async fn collections(&self) -> Vec<OwnedObjectPath> {
            OwnedObjectPath::try_from(COLLECTION_PFAD)
                .into_iter()
                .collect()
        }
    }

    struct SecretCollection {
        zustand: Arc<Mutex<ProxyZustand>>,
    }

    #[interface(name = "org.freedesktop.Secret.Collection")]
    impl SecretCollection {
        async fn delete(&self) -> zbus::fdo::Result<OwnedObjectPath> {
            Err(fdo_denied("delete collection denied"))
        }

        async fn search_items(
            &self,
            attributes: HashMap<String, String>,
        ) -> zbus::fdo::Result<Vec<OwnedObjectPath>> {
            if !erlaubte_attribute(attributes.iter()) {
                return Ok(Vec::new());
            }
            let z = self
                .zustand
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("state lock".to_owned()))?;
            Ok(z.items
                .iter()
                .filter(|item| item.attributes == attributes)
                .map(|item| item.pfad.clone())
                .collect())
        }

        async fn create_item(
            &self,
            properties: HashMap<String, OwnedVariant>,
            secret: DbusSecret,
            replace: bool,
            #[zbus(connection)] conn: &Connection,
        ) -> zbus::fdo::Result<(OwnedObjectPath, OwnedObjectPath)> {
            let attrs = extrahiere_attribute(&properties)?;
            if !erlaubte_attribute(attrs.iter()) {
                return Err(fdo_denied("attributes not allowlisted"));
            }
            let label = extrahiere_label(&properties).unwrap_or_else(|| "antigravity".to_owned());
            let session_pfad = secret.session.as_str().to_owned();
            let inhalt = secret.value;
            let content_type = if secret.content_type.is_empty() {
                "text/plain".to_owned()
            } else {
                secret.content_type
            };
            let jetzt = unix_sekunden();

            let (item_pfad, neu_exportieren) = {
                let mut z = self
                    .zustand
                    .lock()
                    .map_err(|_| zbus::fdo::Error::Failed("state lock".to_owned()))?;
                if !z.sessions.contains(&session_pfad) {
                    return Err(fdo_invalid("invalid session"));
                }
                if replace
                    && let Some(vorhanden) =
                        z.items.iter_mut().find(|item| item.attributes == attrs)
                {
                    vorhanden.label = label;
                    vorhanden.secret = inhalt;
                    vorhanden.content_type = content_type;
                    vorhanden.modified = jetzt;
                    (vorhanden.pfad.clone(), false)
                } else {
                    let nr = z.naechstes_item;
                    z.naechstes_item += 1;
                    let text = format!("{COLLECTION_PFAD}/i{nr}");
                    let pfad = OwnedObjectPath::try_from(text)
                        .map_err(|_| zbus::fdo::Error::Failed("item path".to_owned()))?;
                    z.items.push(VirtuellesItem {
                        pfad: pfad.clone(),
                        label,
                        attributes: attrs,
                        secret: inhalt,
                        content_type,
                        created: jetzt,
                        modified: jetzt,
                    });
                    (pfad, true)
                }
            };

            if neu_exportieren {
                conn.object_server()
                    .at(
                        item_pfad.as_ref(),
                        SecretItem {
                            pfad: item_pfad.to_string(),
                            zustand: Arc::clone(&self.zustand),
                        },
                    )
                    .await
                    .map_err(|e| zbus::fdo::Error::Failed(format!("item export: {e}")))?;
            }

            let prompt = OwnedObjectPath::try_from("/")
                .map_err(|_| zbus::fdo::Error::Failed("root path".to_owned()))?;
            Ok((item_pfad, prompt))
        }

        #[zbus(property)]
        async fn items(&self) -> Vec<OwnedObjectPath> {
            self.zustand
                .lock()
                .map(|z| z.items.iter().map(|i| i.pfad.clone()).collect())
                .unwrap_or_default()
        }

        #[zbus(property)]
        async fn label(&self) -> String {
            "agy".to_owned()
        }

        #[zbus(property)]
        async fn locked(&self) -> bool {
            false
        }

        #[zbus(property)]
        async fn created(&self) -> u64 {
            0
        }

        #[zbus(property)]
        async fn modified(&self) -> u64 {
            0
        }
    }

    fn extrahiere_attribute(
        properties: &HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<HashMap<String, String>> {
        let Some(wert) = properties.get("org.freedesktop.Secret.Item.Attributes") else {
            return Err(fdo_invalid("missing item attributes"));
        };
        HashMap::<String, String>::try_from(wert.clone())
            .map_err(|_| fdo_invalid("invalid item attributes"))
    }

    fn extrahiere_label(properties: &HashMap<String, OwnedVariant>) -> Option<String> {
        properties
            .get("org.freedesktop.Secret.Item.Label")
            .and_then(|v| String::try_from(v.clone()).ok())
    }

    struct SecretItem {
        pfad: String,
        zustand: Arc<Mutex<ProxyZustand>>,
    }

    #[interface(name = "org.freedesktop.Secret.Item")]
    impl SecretItem {
        async fn delete(&self) -> zbus::fdo::Result<OwnedObjectPath> {
            Err(fdo_denied("delete item denied"))
        }

        async fn get_secret(&self, session: ObjectPath<'_>) -> zbus::fdo::Result<(DbusSecret,)> {
            let z = self
                .zustand
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("state lock".to_owned()))?;
            if !z.sessions.contains(session.as_str()) {
                return Err(fdo_invalid("invalid session"));
            }
            let Some(item) = z.items.iter().find(|i| i.pfad.as_str() == self.pfad) else {
                return Err(fdo_invalid("unknown item"));
            };
            Ok((DbusSecret {
                session: OwnedObjectPath::from(session),
                parameters: Vec::new(),
                value: item.secret.clone(),
                content_type: item.content_type.clone(),
            },))
        }

        async fn set_secret(&self, _secret: DbusSecret) -> zbus::fdo::Result<()> {
            Err(fdo_denied("set secret denied"))
        }

        #[zbus(property)]
        async fn locked(&self) -> bool {
            false
        }

        #[zbus(property)]
        async fn attributes(&self) -> HashMap<String, String> {
            self.zustand
                .lock()
                .ok()
                .and_then(|z| {
                    z.items
                        .iter()
                        .find(|i| i.pfad.as_str() == self.pfad)
                        .map(|i| i.attributes.clone())
                })
                .unwrap_or_default()
        }

        #[zbus(property)]
        async fn label(&self) -> String {
            self.zustand
                .lock()
                .ok()
                .and_then(|z| {
                    z.items
                        .iter()
                        .find(|i| i.pfad.as_str() == self.pfad)
                        .map(|i| i.label.clone())
                })
                .unwrap_or_default()
        }

        #[zbus(property, name = "Type")]
        async fn item_type(&self) -> String {
            "org.freedesktop.Secret.Generic".to_owned()
        }

        #[zbus(property)]
        async fn created(&self) -> u64 {
            self.zustand
                .lock()
                .ok()
                .and_then(|z| {
                    z.items
                        .iter()
                        .find(|i| i.pfad.as_str() == self.pfad)
                        .map(|i| i.created)
                })
                .unwrap_or(0)
        }

        #[zbus(property)]
        async fn modified(&self) -> u64 {
            self.zustand
                .lock()
                .ok()
                .and_then(|z| {
                    z.items
                        .iter()
                        .find(|i| i.pfad.as_str() == self.pfad)
                        .map(|i| i.modified)
                })
                .unwrap_or(0)
        }
    }

    struct SecretSession {
        pfad: String,
        zustand: Arc<Mutex<ProxyZustand>>,
    }

    #[interface(name = "org.freedesktop.Secret.Session")]
    impl SecretSession {
        async fn close(
            &self,
            #[zbus(object_server)] server: &zbus::ObjectServer,
            #[zbus(signal_emitter)] _emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<()> {
            if let Ok(mut z) = self.zustand.lock() {
                z.sessions.remove(&self.pfad);
            }
            let _ = server.remove::<SecretSession, _>(self.pfad.as_str()).await;
            Ok(())
        }
    }

    /// Laufender privater D-Bus-Secret-Service-Proxy fuer Antigravity.
    pub struct GeheimnisProxy {
        socket_dir: PathBuf,
        socket_pfad: PathBuf,
        basis_fd: OwnedFd,
        socket_dir_name: String,
        control_dir_name: String,
        socket_dir_fd: OwnedFd,
        control_dir_fd: OwnedFd,
        daemon: Option<Child>,
        stopp: Option<tokio::sync::oneshot::Sender<()>>,
        bus_thread: Option<JoinHandle<()>>,
    }

    impl GeheimnisProxy {
        /// Startet den Proxy mit einem synthetischen In-Memory-Store (ohne Host-Keyring-Zugriff).
        ///
        /// # Errors
        ///
        /// Gibt einen Fehler zurück, wenn die Runtime-Basis nicht ermittelt oder der Proxy
        /// nicht gestartet werden kann.
        pub fn starten_mit_store(store: Vec<GeheimnisEintrag>) -> Result<Self, Fehler> {
            let basis = crate::broker::runtime_basis()?;
            Self::starten_mit_store_in(&basis, store)
        }

        /// Startet den Proxy mit einem In-Memory-Store unterhalb eines angegebenen Basisordners.
        ///
        /// # Errors
        ///
        /// Gibt einen Fehler zurück, wenn Socket-Ordner, `dbus-daemon` oder D-Bus-Export
        /// fehlschlagen.
        pub fn starten_mit_store_in(
            basis: &Path,
            store: Vec<GeheimnisEintrag>,
        ) -> Result<Self, Fehler> {
            starten_intern(basis, store)
        }

        /// Liest einmalig die allowlisteten Antigravity-Geheimnisse vom Host-Session-Bus
        /// (falls vorhanden und entsperrt), merkt sie im zentralen Geheimnisfilter und
        /// startet den isolierten Proxy.
        ///
        /// # Errors
        ///
        /// Gibt einen Fehler zurück, wenn die Runtime-Basis nicht ermittelt, der Host-Preflight
        /// oder der Start des isolierten Proxys fehlschlägt.
        pub fn starten_fuer_agy() -> Result<Self, Fehler> {
            let basis = crate::broker::runtime_basis()?;
            let eintraege = lese_host_agy_geheimnisse()?;
            for eintrag in &eintraege {
                agy_geheimnis_merken(&eintrag.secret);
            }
            starten_intern(&basis, eintraege)
        }

        /// Verzeichnis, das ausschliesslich den Socket `bus` enthaelt (0700).
        #[must_use]
        pub fn socket_dir(&self) -> &Path {
            &self.socket_dir
        }

        /// Absoluter Pfad zum D-Bus-Socket (`<socket_dir>/bus`).
        #[must_use]
        pub fn socket_pfad(&self) -> &Path {
            &self.socket_pfad
        }

        /// `DBUS_SESSION_BUS_ADDRESS`-Wert fuer den Kindprozess.
        #[must_use]
        pub fn bus_adresse(&self) -> String {
            format!("unix:path={}", self.socket_pfad.display())
        }

        /// Faehrt Proxy und `dbus-daemon` herunter und loescht beide Runtime-Ordner.
        pub fn beenden(mut self) {
            self.herunterfahren();
        }

        fn herunterfahren(&mut self) {
            if let Some(tx) = self.stopp.take() {
                let _ = tx.send(());
            }
            if let Some(t) = self.bus_thread.take() {
                let _ = t.join();
            }
            if let Some(mut kind) = self.daemon.take() {
                let _ = kind.kill();
                let _ = kind.wait();
            }
            let _ = unlinkat(&self.socket_dir_fd, "bus", AtFlags::empty());
            let _ = unlinkat(&self.control_dir_fd, "bus.conf", AtFlags::empty());
            let _ = unlinkat(
                &self.basis_fd,
                self.socket_dir_name.as_str(),
                AtFlags::REMOVEDIR,
            );
            let _ = unlinkat(
                &self.basis_fd,
                self.control_dir_name.as_str(),
                AtFlags::REMOVEDIR,
            );
        }
    }

    impl Drop for GeheimnisProxy {
        fn drop(&mut self) {
            self.herunterfahren();
        }
    }

    fn proxy_fehler(was: &str, f: impl std::fmt::Display) -> Fehler {
        Fehler::Bedienung(format!("run: Geheimnis-Proxy: {was}: {f}"))
    }

    fn basis_oeffnen(basis: &Path) -> Result<(OwnedFd, PathBuf), Fehler> {
        use std::os::unix::fs::DirBuilderExt as _;
        let absolut = std::path::absolute(basis).map_err(|f| proxy_fehler("Pfad", f))?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&absolut)
            .map_err(|f| proxy_fehler("Runtime-Ordner nicht anlegbar", f))?;
        let kanonisch = std::fs::canonicalize(&absolut).map_err(|f| proxy_fehler("Pfad", f))?;
        if kanonisch != absolut {
            return Err(proxy_fehler(
                "Runtime-Ordner ist oder liegt hinter einem Symlink",
                absolut.display(),
            ));
        }
        let fd = openat(
            CWD,
            &absolut,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|f| proxy_fehler("Runtime-Ordner nicht offen", f))?;
        ordner_pruefen(&fd, &absolut)?;
        Ok((fd, absolut))
    }

    fn ordner_pruefen(fd: &OwnedFd, pfad: &Path) -> Result<(), Fehler> {
        let st = fstat(fd).map_err(|f| proxy_fehler("fstat", f))?;
        if st.st_uid != rustix::process::getuid().as_raw() || st.st_mode & 0o777 != 0o700 {
            return Err(proxy_fehler(
                "Ordner gehört nicht der eigenen UID oder ist nicht 0700",
                pfad.display(),
            ));
        }
        Ok(())
    }

    fn unterordner_anlegen(
        basis_fd: &OwnedFd,
        basis: &Path,
        name: &str,
    ) -> Result<OwnedFd, Fehler> {
        mkdirat(basis_fd, name, Mode::from_raw_mode(0o700))
            .map_err(|f| proxy_fehler("Unterordner nicht anlegbar", f))?;
        let fd = openat(
            basis_fd,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|f| proxy_fehler("Unterordner nicht offen", f))?;
        fchmod(&fd, Mode::from_raw_mode(0o700)).map_err(|f| proxy_fehler("chmod", f))?;
        ordner_pruefen(&fd, &basis.join(name))?;
        Ok(fd)
    }

    fn bus_conf_schreiben(control_fd: &OwnedFd, socket_pfad: &Path) -> Result<(), Fehler> {
        let fd = openat(
            control_fd,
            "bus.conf",
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|f| proxy_fehler("bus.conf nicht anlegbar", f))?;
        let conf = bus_conf_inhalt(socket_pfad);
        let mut datei = std::fs::File::from(fd);
        datei
            .write_all(conf.as_bytes())
            .map_err(|f| proxy_fehler("bus.conf schreiben", f))
    }

    fn bus_conf_inhalt(socket_pfad: &Path) -> String {
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <deny send_destination="*"/>
    <deny own="*"/>
    <deny eavesdrop="true"/>
    <allow send_destination="org.freedesktop.DBus"/>
    <allow send_destination="org.freedesktop.secrets"/>
    <allow send_requested_reply="true"/>
    <allow receive_requested_reply="true"/>
    <allow receive_sender="org.freedesktop.DBus"/>
    <allow own="org.freedesktop.secrets"/>
  </policy>
</busconfig>
"#,
            socket_pfad.display()
        )
    }

    fn warte_auf_socket(socket_pfad: &Path, daemon: &mut Child) -> Result<(), Fehler> {
        let ende = Instant::now() + DAEMON_START_FRIST;
        while Instant::now() < ende {
            if let Ok(Some(status)) = daemon.try_wait() {
                return Err(proxy_fehler(
                    "dbus-daemon vorzeitig beendet",
                    format!("status {status}"),
                ));
            }
            if socket_pfad.exists() && UnixStream::connect(socket_pfad).is_ok() {
                return Ok(());
            }
            std::thread::sleep(DAEMON_POLL);
        }
        Err(proxy_fehler(
            "dbus-daemon Socket nicht rechtzeitig bereit",
            socket_pfad.display(),
        ))
    }

    fn json_strings_merken(wert: &serde_json::Value) {
        match wert {
            serde_json::Value::String(s) if s.len() >= 6 => {
                kalnor_security::aktiven_schluessel_merken("AGY_OAUTH_TOKEN_FELD", s);
            }
            serde_json::Value::Array(eintraege) => {
                for e in eintraege {
                    json_strings_merken(e);
                }
            }
            serde_json::Value::Object(map) => {
                for e in map.values() {
                    json_strings_merken(e);
                }
            }
            _ => {}
        }
    }

    pub(super) fn agy_geheimnis_merken(secret: &[u8]) {
        if let Ok(text) = std::str::from_utf8(secret) {
            kalnor_security::aktiven_schluessel_merken("AGY_OAUTH_TOKEN", text);
            if let Ok(wert) = serde_json::from_str::<serde_json::Value>(text) {
                json_strings_merken(&wert);
            }
        }
    }

    struct StartAufraeumer<'a> {
        basis_fd: &'a OwnedFd,
        socket_dir_name: &'a str,
        control_dir_name: &'a str,
        socket_dir_fd: Option<OwnedFd>,
        control_dir_fd: Option<OwnedFd>,
        daemon: Option<Child>,
    }

    impl<'a> StartAufraeumer<'a> {
        fn entwaffnen(mut self) -> Result<(OwnedFd, OwnedFd, Child), Fehler> {
            let (Some(socket_dir_fd), Some(control_dir_fd), Some(daemon)) = (
                self.socket_dir_fd.take(),
                self.control_dir_fd.take(),
                self.daemon.take(),
            ) else {
                return Err(proxy_fehler(
                    "Startzustand unvollstaendig",
                    "socket_dir_fd, control_dir_fd oder daemon fehlt",
                ));
            };
            std::mem::forget(self);
            Ok((socket_dir_fd, control_dir_fd, daemon))
        }
    }

    impl Drop for StartAufraeumer<'_> {
        fn drop(&mut self) {
            if let Some(mut d) = self.daemon.take() {
                let _ = d.kill();
                let _ = d.wait();
            }
            if let Some(fd) = self.socket_dir_fd.as_ref() {
                let _ = unlinkat(fd, "bus", AtFlags::empty());
            }
            if let Some(fd) = self.control_dir_fd.as_ref() {
                let _ = unlinkat(fd, "bus.conf", AtFlags::empty());
            }
            if self.control_dir_fd.is_some() {
                let _ = unlinkat(self.basis_fd, self.control_dir_name, AtFlags::REMOVEDIR);
            }
            if self.socket_dir_fd.is_some() {
                let _ = unlinkat(self.basis_fd, self.socket_dir_name, AtFlags::REMOVEDIR);
            }
        }
    }

    struct BusThreadHandle {
        bus_thread: JoinHandle<()>,
        stopp_tx: tokio::sync::oneshot::Sender<()>,
        bereit_rx: std::sync::mpsc::Receiver<Result<(), String>>,
    }

    fn starte_bus_thread(
        adresse: String,
        zustand: Arc<Mutex<ProxyZustand>>,
    ) -> Result<BusThreadHandle, Fehler> {
        let (bereit_tx, bereit_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let (stopp_tx, stopp_rx) = tokio::sync::oneshot::channel::<()>();
        let bus_thread = std::thread::Builder::new()
            .name("kalnor-security-proxy".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = bereit_tx.send(Err(format!("tokio runtime: {e}")));
                        return;
                    }
                };
                rt.block_on(async move {
                    match verbinde_und_exportiere(&adresse, zustand).await {
                        Ok(conn) => {
                            let _ = bereit_tx.send(Ok(()));
                            let _ = stopp_rx.await;
                            drop(conn);
                        }
                        Err(e) => {
                            let _ = bereit_tx.send(Err(e));
                        }
                    }
                });
            })
            .map_err(|f| proxy_fehler("Proxy-Faden", f))?;
        Ok(BusThreadHandle {
            bus_thread,
            stopp_tx,
            bereit_rx,
        })
    }

    fn starten_intern(
        basis: &Path,
        store: Vec<GeheimnisEintrag>,
    ) -> Result<GeheimnisProxy, Fehler> {
        let nr = INSTANZ_ZAEHLER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let socket_dir_name = format!("agp-b-{pid}-{nr}");
        let control_dir_name = format!("agp-c-{pid}-{nr}");

        let (basis_fd, basis_kanonisch) = basis_oeffnen(basis)?;
        let socket_dir = basis_kanonisch.join(&socket_dir_name);
        let control_dir = basis_kanonisch.join(&control_dir_name);
        let socket_pfad = socket_dir.join("bus");

        if socket_pfad.as_os_str().len() > SOCKET_PFAD_MAX {
            return Err(Fehler::Bedienung(format!(
                "run: Geheimnis-Proxy Socket-Pfad zu lang (über {SOCKET_PFAD_MAX} Zeichen): {}",
                socket_pfad.display()
            )));
        }

        let mut aufraeumer = StartAufraeumer {
            basis_fd: &basis_fd,
            socket_dir_name: &socket_dir_name,
            control_dir_name: &control_dir_name,
            socket_dir_fd: None,
            control_dir_fd: None,
            daemon: None,
        };
        aufraeumer.socket_dir_fd = Some(unterordner_anlegen(
            &basis_fd,
            &basis_kanonisch,
            &socket_dir_name,
        )?);
        let control_dir_fd = unterordner_anlegen(&basis_fd, &basis_kanonisch, &control_dir_name)?;
        bus_conf_schreiben(&control_dir_fd, &socket_pfad)?;
        aufraeumer.control_dir_fd = Some(control_dir_fd);

        let conf_pfad = control_dir.join("bus.conf");
        let daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", conf_pfad.display()))
            .arg("--nofork")
            .arg("--nopidfile")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|f| proxy_fehler("dbus-daemon Start", f))?;
        aufraeumer.daemon = Some(daemon);

        if let Some(daemon) = aufraeumer.daemon.as_mut() {
            warte_auf_socket(&socket_pfad, daemon)?;
        }

        let adresse = format!("unix:path={}", socket_pfad.display());
        let zustand = Arc::new(Mutex::new(ProxyZustand::aus_eintraegen(store)));
        let BusThreadHandle {
            bus_thread,
            stopp_tx,
            bereit_rx,
        } = starte_bus_thread(adresse, zustand)?;

        let (socket_dir_fd, control_dir_fd, daemon) = aufraeumer.entwaffnen()?;
        let mut proxy = GeheimnisProxy {
            socket_dir,
            socket_pfad,
            basis_fd,
            socket_dir_name,
            control_dir_name,
            socket_dir_fd,
            control_dir_fd,
            daemon: Some(daemon),
            stopp: Some(stopp_tx),
            bus_thread: Some(bus_thread),
        };

        match bereit_rx.recv() {
            Ok(Ok(())) => Ok(proxy),
            Ok(Err(e)) => {
                proxy.herunterfahren();
                Err(proxy_fehler("D-Bus-Export", e))
            }
            Err(_) => {
                proxy.herunterfahren();
                Err(proxy_fehler(
                    "D-Bus-Export",
                    "Proxy-Faden unerwartet beendet",
                ))
            }
        }
    }

    async fn verbinde_und_exportiere(
        adresse: &str,
        zustand: Arc<Mutex<ProxyZustand>>,
    ) -> Result<Connection, String> {
        let mut builder = zbus::connection::Builder::address(adresse)
            .serve_at(
                SERVICE_PFAD,
                SecretService {
                    zustand: Arc::clone(&zustand),
                },
            )
            .serve_at(
                COLLECTION_PFAD,
                SecretCollection {
                    zustand: Arc::clone(&zustand),
                },
            )
            .serve_at(
                DEFAULT_ALIAS_PFAD,
                SecretCollection {
                    zustand: Arc::clone(&zustand),
                },
            );

        let items: Vec<OwnedObjectPath> = zustand
            .lock()
            .map(|z| z.items.iter().map(|i| i.pfad.clone()).collect())
            .map_err(|_| "state lock".to_owned())?;
        for pfad in items {
            let pfad_str = pfad.to_string();
            builder = builder.serve_at(
                pfad,
                SecretItem {
                    pfad: pfad_str,
                    zustand: Arc::clone(&zustand),
                },
            );
        }

        // Erst alle Objekte exportieren, dann `org.freedesktop.secrets` ohne AllowReplacement anfordern.
        builder
            .allow_name_replacements(false)
            .replace_existing_names(false)
            .name(BUS_NAME)
            .build()
            .await
            .map_err(|e| format!("zbus build: {e}"))
    }

    fn lese_host_agy_geheimnisse() -> Result<Vec<GeheimnisEintrag>, Fehler> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|f| proxy_fehler("Host-Preflight Runtime", f))?;
        rt.block_on(lese_host_agy_geheimnisse_async())
    }

    async fn suche_agy_item_pfade(
        conn: &Connection,
        service: &zbus::Proxy<'_>,
        attrs: &HashMap<String, String>,
    ) -> Vec<OwnedObjectPath> {
        let mut unlocked_pfade: Vec<OwnedObjectPath> = match service
            .call::<_, _, (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)>("SearchItems", &(attrs,))
            .await
        {
            Ok((unlocked, _locked)) => unlocked,
            Err(_) => return Vec::new(),
        };

        if unlocked_pfade.is_empty()
            && let Ok(alias_pfad) = service
                .call::<_, _, OwnedObjectPath>("ReadAlias", &("default",))
                .await
            && alias_pfad.as_str() != "/"
            && let Ok(coll) = zbus::Proxy::new(
                conn,
                BUS_NAME,
                alias_pfad.as_ref(),
                "org.freedesktop.Secret.Collection",
            )
            .await
            && let Ok(gefundene) = coll
                .call::<_, _, Vec<OwnedObjectPath>>("SearchItems", &(attrs,))
                .await
        {
            unlocked_pfade = gefundene;
        }
        unlocked_pfade
    }

    async fn lese_host_agy_geheimnisse_async() -> Result<Vec<GeheimnisEintrag>, Fehler> {
        let Ok(conn) = Connection::session().await else {
            return Ok(Vec::new());
        };
        let Ok(service) = zbus::Proxy::new(
            &conn,
            BUS_NAME,
            SERVICE_PFAD,
            "org.freedesktop.Secret.Service",
        )
        .await
        else {
            return Ok(Vec::new());
        };

        let attrs: HashMap<String, String> = HashMap::from([
            ("service".to_owned(), AGY_ATTR_SERVICE.to_owned()),
            ("username".to_owned(), AGY_ATTR_USERNAME.to_owned()),
        ]);

        let unlocked_pfade = suche_agy_item_pfade(&conn, &service, &attrs).await;
        if unlocked_pfade.is_empty() {
            return Ok(Vec::new());
        }

        let leer = Variant::from(Str::from(""));
        let Ok((_, session_pfad)) = service
            .call::<_, _, (OwnedVariant, OwnedObjectPath)>("OpenSession", &("plain", &leer))
            .await
        else {
            return Ok(Vec::new());
        };

        let item_refs: Vec<ObjectPath<'_>> = unlocked_pfade.iter().map(|p| p.as_ref()).collect();
        let mut geheimnisse: HashMap<OwnedObjectPath, DbusSecret> = service
            .call("GetSecrets", &(item_refs, session_pfad.as_ref()))
            .await
            .unwrap_or_default();

        if geheimnisse.is_empty() {
            for pfad in &unlocked_pfade {
                if let Ok(item_proxy) = zbus::Proxy::new(
                    &conn,
                    BUS_NAME,
                    pfad.as_ref(),
                    "org.freedesktop.Secret.Item",
                )
                .await
                    && let Ok(secret) = item_proxy
                        .call::<_, _, DbusSecret>("GetSecret", &(session_pfad.as_ref(),))
                        .await
                {
                    geheimnisse.insert(pfad.clone(), secret);
                }
            }
        }

        if let Ok(sess_proxy) = zbus::Proxy::new(
            &conn,
            BUS_NAME,
            session_pfad.as_ref(),
            "org.freedesktop.Secret.Session",
        )
        .await
        {
            let _: Result<(), _> = sess_proxy.call("Close", &()).await;
        }

        let mut eintraege = Vec::new();
        for (_pfad, secret_struct) in geheimnisse {
            if !secret_struct.value.is_empty() {
                eintraege.push(GeheimnisEintrag {
                    label: "antigravity".to_owned(),
                    attributes: BTreeMap::from([
                        ("service".to_owned(), AGY_ATTR_SERVICE.to_owned()),
                        ("username".to_owned(), AGY_ATTR_USERNAME.to_owned()),
                    ]),
                    secret: secret_struct.value,
                    content_type: secret_struct.content_type,
                });
            }
        }
        Ok(eintraege)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt as _;

        fn test_rt() -> tokio::runtime::Runtime {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        }

        fn test_basis() -> (tempfile::TempDir, PathBuf) {
            let dir = tempfile::tempdir().unwrap();
            let basis = dir.path().join("rt");
            (dir, basis)
        }

        #[test]
        fn list_names_enthaelt_nur_dbus_secrets_und_eigene_verbindung() {
            let (_dir, basis) = test_basis();
            let store = vec![GeheimnisEintrag::fuer_agy(
                b"dummy-test-token-0000".to_vec(),
            )];
            let proxy = GeheimnisProxy::starten_mit_store_in(&basis, store).unwrap();
            let addr = proxy.bus_adresse();

            let rt = test_rt();
            rt.block_on(async {
                let conn = zbus::connection::Builder::address(addr.as_str())
                    .build()
                    .await
                    .unwrap();
                let dbus = zbus::fdo::DBusProxy::new(&conn).await.unwrap();
                let namen: Vec<String> = dbus
                    .list_names()
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|n| n.to_string())
                    .collect();

                assert!(namen.contains(&"org.freedesktop.DBus".to_owned()));
                assert!(namen.contains(&"org.freedesktop.secrets".to_owned()));
                for name in &namen {
                    assert!(
                        name == "org.freedesktop.DBus"
                            || name == "org.freedesktop.secrets"
                            || name.starts_with(':'),
                        "unerwarteter Bus-Name: {name}"
                    );
                }
            });
        }

        #[test]
        fn allowlist_filtert_leere_und_fremde_abfragen_und_prueft_session() {
            let (_dir, basis) = test_basis();
            let fremd = GeheimnisEintrag {
                label: "mail".to_owned(),
                attributes: BTreeMap::from([
                    ("service".to_owned(), "mail-mcp".to_owned()),
                    ("username".to_owned(), "user".to_owned()),
                ]),
                secret: b"fremd-token".to_vec(),
                content_type: "text/plain".to_owned(),
            };
            let store = vec![
                GeheimnisEintrag::fuer_agy(b"dummy-test-token-0000".to_vec()),
                fremd,
            ];
            let proxy = GeheimnisProxy::starten_mit_store_in(&basis, store).unwrap();
            let addr = proxy.bus_adresse();

            let rt = test_rt();
            rt.block_on(async {
                let conn = zbus::connection::Builder::address(addr.as_str())
                    .build()
                    .await
                    .unwrap();
                let svc = zbus::Proxy::new(
                    &conn,
                    BUS_NAME,
                    SERVICE_PFAD,
                    "org.freedesktop.Secret.Service",
                )
                .await
                .unwrap();
                let coll = zbus::Proxy::new(
                    &conn,
                    BUS_NAME,
                    DEFAULT_ALIAS_PFAD,
                    "org.freedesktop.Secret.Collection",
                )
                .await
                .unwrap();

                // 1. Leeres Dict -> leer.
                let leer: HashMap<String, String> = HashMap::new();
                let (u, l): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
                    svc.call("SearchItems", &(&leer,)).await.unwrap();
                assert!(u.is_empty() && l.is_empty());
                let c_leer: Vec<OwnedObjectPath> =
                    coll.call("SearchItems", &(&leer,)).await.unwrap();
                assert!(c_leer.is_empty());

                // 2. Fremdes Dict (mail-mcp) -> leer.
                let mail = HashMap::from([
                    ("service".to_owned(), "mail-mcp".to_owned()),
                    ("username".to_owned(), "user".to_owned()),
                ]);
                let (u_mail, _): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
                    svc.call("SearchItems", &(&mail,)).await.unwrap();
                assert!(u_mail.is_empty());
                let c_mail: Vec<OwnedObjectPath> =
                    coll.call("SearchItems", &(&mail,)).await.unwrap();
                assert!(c_mail.is_empty());

                // 3. Teilweiser Match -> leer.
                let halb = HashMap::from([("service".to_owned(), "gemini".to_owned())]);
                let c_halb: Vec<OwnedObjectPath> =
                    coll.call("SearchItems", &(&halb,)).await.unwrap();
                assert!(c_halb.is_empty());

                // 4. Exakter Antigravity-Match -> genau 1 Item.
                let agy = HashMap::from([
                    ("service".to_owned(), "gemini".to_owned()),
                    ("username".to_owned(), "antigravity".to_owned()),
                ]);
                let (u_agy, _): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
                    svc.call("SearchItems", &(&agy,)).await.unwrap();
                assert_eq!(u_agy.len(), 1);
                let c_agy: Vec<OwnedObjectPath> = coll.call("SearchItems", &(&agy,)).await.unwrap();
                assert_eq!(c_agy, u_agy);

                // 5. Andere Algorithmen als "plain" werden abgelehnt.
                let leer_var = Variant::from(Str::from(""));
                assert!(
                    svc.call::<_, _, (OwnedVariant, OwnedObjectPath)>(
                        "OpenSession",
                        &("dh-ietf1024-sha256-aes128-cbc-pkcs7", &leer_var),
                    )
                    .await
                    .is_err()
                );

                // 6. GetSecret mit ungueltiger/fremder Session wird abgelehnt.
                let item_proxy = zbus::Proxy::new(
                    &conn,
                    BUS_NAME,
                    u_agy[0].as_ref(),
                    "org.freedesktop.Secret.Item",
                )
                .await
                .unwrap();
                let fremde_sess =
                    ObjectPath::try_from("/org/freedesktop/secrets/session/fremd").unwrap();
                assert!(
                    item_proxy
                        .call::<_, _, DbusSecret>("GetSecret", &(fremde_sess.clone(),))
                        .await
                        .is_err()
                );
                let item_ref = [u_agy[0].as_ref()];
                assert!(
                    svc.call::<_, _, HashMap<OwnedObjectPath, DbusSecret>>(
                        "GetSecrets",
                        &(&item_ref[..], fremde_sess),
                    )
                    .await
                    .is_err()
                );

                // Introspection auf Item-Objekt: GetSecret muss genau ein out-Arg "(oayays)" exportieren.
                let intro_proxy = zbus::Proxy::new(
                    &conn,
                    BUS_NAME,
                    u_agy[0].as_ref(),
                    "org.freedesktop.DBus.Introspectable",
                )
                .await
                .unwrap();
                let xml: String = intro_proxy.call("Introspect", &()).await.unwrap();
                let get_secret_block = xml
                    .split("<method name=\"GetSecret\">")
                    .nth(1)
                    .and_then(|rest| rest.split("</method>").next())
                    .expect("GetSecret fehlt im Introspection-XML");
                let out_args: Vec<&str> = get_secret_block
                    .lines()
                    .filter(|z| z.contains("direction=\"out\""))
                    .collect();
                assert_eq!(out_args.len(), 1, "{get_secret_block}");
                assert!(
                    out_args[0].contains("type=\"(oayays)\""),
                    "falsche Signatur: {get_secret_block}"
                );

                // 7. Mit gueltiger "plain"-Session funktioniert GetSecret; nach Close nicht mehr.
                let (_, sess_pfad): (OwnedVariant, OwnedObjectPath) = svc
                    .call("OpenSession", &("plain", &leer_var))
                    .await
                    .unwrap();
                let msg = item_proxy
                    .call_method("GetSecret", &(sess_pfad.as_ref(),))
                    .await
                    .unwrap();
                // zbus <= 6.7 liefert "(oayays)", zbus >= 6.8 unterscheidet eine einzelne
                // Struktur im Body explizit von flachen Feldern und liefert "((oayays))".
                let body_sig = msg.body().signature().to_string();
                assert!(
                    matches!(body_sig.as_str(), "(oayays)" | "((oayays))"),
                    "unerwartete Body-Signatur: {body_sig}"
                );
                let geh: DbusSecret = msg.body().deserialize().unwrap();
                assert_eq!(geh.value, b"dummy-test-token-0000");
                let dbg_geh = format!("{geh:?}");
                assert!(dbg_geh.contains("[REDACTED]"), "{dbg_geh}");
                assert!(!dbg_geh.contains("dummy-test-token-0000"), "{dbg_geh}");

                let sess_proxy = zbus::Proxy::new(
                    &conn,
                    BUS_NAME,
                    sess_pfad.as_ref(),
                    "org.freedesktop.Secret.Session",
                )
                .await
                .unwrap();
                sess_proxy.call::<_, _, ()>("Close", &()).await.unwrap();
                assert!(
                    item_proxy
                        .call::<_, _, DbusSecret>("GetSecret", &(sess_pfad.as_ref(),))
                        .await
                        .is_err()
                );

                // 8. CreateItem lehnt fremde Attribute ab.
                let fremd_props = HashMap::from([(
                    "org.freedesktop.Secret.Item.Attributes".to_owned(),
                    OwnedVariant::try_from(Variant::from(mail)).unwrap(),
                )]);
                let fake_secret = DbusSecret {
                    session: OwnedObjectPath::try_from("/org/freedesktop/secrets/session/s0")
                        .unwrap(),
                    parameters: Vec::new(),
                    value: b"x".to_vec(),
                    content_type: "text/plain".to_owned(),
                };
                assert!(
                    coll.call::<_, _, (OwnedObjectPath, OwnedObjectPath)>(
                        "CreateItem",
                        &(fremd_props, fake_secret, true),
                    )
                    .await
                    .is_err()
                );
            });
        }

        #[test]
        fn fremde_dienste_sind_nicht_aktivierbar_oder_erreichbar() {
            let (_dir, basis) = test_basis();
            let proxy = GeheimnisProxy::starten_mit_store_in(&basis, Vec::new()).unwrap();
            let addr = proxy.bus_adresse();

            let rt = test_rt();
            rt.block_on(async {
                let conn = zbus::connection::Builder::address(addr.as_str())
                    .build()
                    .await
                    .unwrap();
                let dbus = zbus::fdo::DBusProxy::new(&conn).await.unwrap();
                let activatable: Vec<String> = dbus
                    .list_activatable_names()
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|n| n.to_string())
                    .collect();
                assert!(!activatable.iter().any(|n| n == "org.kde.KWin"));
                assert!(
                    !activatable
                        .iter()
                        .any(|n| n == "org.freedesktop.portal.Desktop")
                );

                let kwin = zbus::Proxy::new(
                    &conn,
                    "org.kde.KWin",
                    "/Scripting",
                    "org.kde.kwin.Scripting",
                )
                .await
                .unwrap();
                assert!(
                    kwin.call::<_, _, bool>("isScriptLoaded", &("x",))
                        .await
                        .is_err()
                );

                let portal = zbus::Proxy::new(
                    &conn,
                    "org.freedesktop.portal.Desktop",
                    "/org/freedesktop/portal/desktop",
                    "org.freedesktop.portal.Settings",
                )
                .await
                .unwrap();
                assert!(
                    portal
                        .call::<_, _, OwnedVariant>(
                            "Read",
                            &("org.freedesktop.appearance", "color-scheme")
                        )
                        .await
                        .is_err()
                );
            });
        }

        #[test]
        fn drop_raeumt_kindprozess_und_beide_runtime_ordner_auf_und_prueft_rechte() {
            let (_dir, basis) = test_basis();
            let proxy = GeheimnisProxy::starten_mit_store_in(&basis, Vec::new()).unwrap();
            let socket_dir = proxy.socket_dir().to_path_buf();
            let control_dir = socket_dir.parent().unwrap().join(&proxy.control_dir_name);
            let socket_pfad = proxy.socket_pfad().to_path_buf();
            let conf_pfad = control_dir.join("bus.conf");

            assert_eq!(
                std::fs::metadata(&socket_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&control_dir)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&conf_pfad).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert!(socket_pfad.exists());
            // Socket-Dir enthaelt ausschliesslich `bus`.
            let eintraege: Vec<_> = std::fs::read_dir(&socket_dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(eintraege, vec![std::ffi::OsString::from("bus")]);

            let pid = proxy.daemon.as_ref().unwrap().id();
            drop(proxy);

            assert!(!socket_dir.exists());
            assert!(!control_dir.exists());
            // Prozess existiert nicht mehr.
            assert!(
                !PathBuf::from(format!("/proc/{pid}")).exists(),
                "dbus-daemon {pid} lebt nach Drop noch"
            );
        }

        #[test]
        fn zu_langer_socket_pfad_wird_abgelehnt() {
            let basis = tempfile::tempdir().unwrap();
            let lang = basis.path().join("a".repeat(95));
            let err = GeheimnisProxy::starten_mit_store_in(&lang, Vec::new())
                .err()
                .expect("zu langer Socket-Pfad muss abgelehnt werden");
            assert!(err.to_string().contains("Socket-Pfad zu lang"), "{err}");
        }

        #[test]
        fn name_squatting_und_fremdes_own_sind_gesperrt() {
            let (_dir, basis) = test_basis();
            let proxy = GeheimnisProxy::starten_mit_store_in(&basis, Vec::new()).unwrap();
            let addr = proxy.bus_adresse();

            let rt = test_rt();
            rt.block_on(async {
                let conn = zbus::connection::Builder::address(addr.as_str())
                    .build()
                    .await
                    .unwrap();
                let res = conn
                    .request_name_with_flags(
                        "org.freedesktop.secrets",
                        zbus::fdo::RequestNameFlags::REPLACE_EXISTING
                            | zbus::fdo::RequestNameFlags::DO_NOT_QUEUE,
                    )
                    .await;
                assert!(
                    !matches!(res, Ok(zbus::fdo::RequestNameReply::PrimaryOwner)),
                    "fremde Verbindung durfte org.freedesktop.secrets nicht uebernehmen: {res:?}"
                );
                assert!(conn.request_name("org.kde.KWin").await.is_err());
            });
        }

        #[test]
        fn create_item_im_speicher_nur_fuer_agy_attribute_und_read_alias_default() {
            let (_dir, basis) = test_basis();
            let proxy = GeheimnisProxy::starten_mit_store_in(&basis, Vec::new()).unwrap();
            let addr = proxy.bus_adresse();

            let rt = test_rt();
            rt.block_on(async {
                let conn = zbus::connection::Builder::address(addr.as_str())
                    .build()
                    .await
                    .unwrap();
                let svc = zbus::Proxy::new(
                    &conn,
                    BUS_NAME,
                    SERVICE_PFAD,
                    "org.freedesktop.Secret.Service",
                )
                .await
                .unwrap();
                let alias: OwnedObjectPath = svc.call("ReadAlias", &("default",)).await.unwrap();
                assert_eq!(alias.as_str(), COLLECTION_PFAD);
                let fremd_alias: OwnedObjectPath =
                    svc.call("ReadAlias", &("other",)).await.unwrap();
                assert_eq!(fremd_alias.as_str(), "/");

                let leer_var = Variant::from(Str::from(""));
                let (_, sess_pfad): (OwnedVariant, OwnedObjectPath) = svc
                    .call("OpenSession", &("plain", &leer_var))
                    .await
                    .unwrap();

                let coll = zbus::Proxy::new(
                    &conn,
                    BUS_NAME,
                    DEFAULT_ALIAS_PFAD,
                    "org.freedesktop.Secret.Collection",
                )
                .await
                .unwrap();
                let agy_attrs = HashMap::from([
                    ("service".to_owned(), "gemini".to_owned()),
                    ("username".to_owned(), "antigravity".to_owned()),
                ]);
                let props = HashMap::from([(
                    "org.freedesktop.Secret.Item.Attributes".to_owned(),
                    OwnedVariant::try_from(Variant::from(agy_attrs.clone())).unwrap(),
                )]);
                let secret = DbusSecret {
                    session: sess_pfad.clone(),
                    parameters: Vec::new(),
                    value: b"refreshed-dummy-token".to_vec(),
                    content_type: "text/plain".to_owned(),
                };
                let (item_pfad, prompt): (OwnedObjectPath, OwnedObjectPath) = coll
                    .call("CreateItem", &(props, secret, true))
                    .await
                    .unwrap();
                assert_eq!(prompt.as_str(), "/");

                let gefundene: Vec<OwnedObjectPath> =
                    coll.call("SearchItems", &(&agy_attrs,)).await.unwrap();
                assert_eq!(gefundene, vec![item_pfad.clone()]);

                let item_ref = [item_pfad.as_ref()];
                let map: HashMap<OwnedObjectPath, DbusSecret> = svc
                    .call("GetSecrets", &(&item_ref[..], sess_pfad.as_ref()))
                    .await
                    .unwrap();
                assert_eq!(map[&item_pfad].value, b"refreshed-dummy-token");
            });
        }

        #[test]
        fn geheimnis_eintrag_debug_schwaerzt_secret_und_bus_conf_ohne_wildcard() {
            let eintrag = GeheimnisEintrag::fuer_agy(b"geheimer-synth-token-1234".to_vec());
            let dbg = format!("{eintrag:?}");
            assert!(dbg.contains("[REDACTED]"), "{dbg}");
            assert!(!dbg.contains("geheimer-synth-token-1234"), "{dbg}");
            assert!(!dbg.contains("103, 101"), "{dbg}");

            let conf = bus_conf_inhalt(Path::new("/tmp/test-bus"));
            assert!(!conf.contains("<allow user="), "{conf}");
        }

        #[test]
        fn agy_geheimnis_merken_registriert_json_felder_fuer_redaction() {
            let payload = br#"{"access_token":"synth-access-secret-99","nested":{"refresh_token":"synth-refresh-secret-88"},"short":"12345"}"#;
            super::agy_geheimnis_merken(payload);
            let gefiltert = kalnor_security::filtern(
                "ausgabe access=synth-access-secret-99 refresh=synth-refresh-secret-88 short=12345",
            );
            assert!(!gefiltert.contains("synth-access-secret-99"), "{gefiltert}");
            assert!(
                !gefiltert.contains("synth-refresh-secret-88"),
                "{gefiltert}"
            );
            assert!(gefiltert.contains("short=12345"), "{gefiltert}");
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod nicht_linux {
    use super::GeheimnisEintrag;
    use crate::fehler::Fehler;
    use std::path::Path;

    pub struct GeheimnisProxy;

    impl GeheimnisProxy {
        pub fn starten_mit_store(_store: Vec<GeheimnisEintrag>) -> Result<Self, Fehler> {
            Err(Fehler::Bedienung(
                "Geheimnis-Proxy wird nur unter Linux unterstützt".to_owned(),
            ))
        }

        pub fn starten_mit_store_in(
            _basis: &Path,
            _store: Vec<GeheimnisEintrag>,
        ) -> Result<Self, Fehler> {
            Err(Fehler::Bedienung(
                "Geheimnis-Proxy wird nur unter Linux unterstützt".to_owned(),
            ))
        }

        pub fn starten_fuer_agy() -> Result<Self, Fehler> {
            Err(Fehler::Bedienung(
                "Geheimnis-Proxy wird nur unter Linux unterstützt".to_owned(),
            ))
        }

        #[must_use]
        pub fn socket_dir(&self) -> &Path {
            Path::new("")
        }

        #[must_use]
        pub fn socket_pfad(&self) -> &Path {
            Path::new("")
        }

        #[must_use]
        pub fn bus_adresse(&self) -> String {
            String::new()
        }

        pub fn beenden(self) {}
    }
}

#[cfg(target_os = "linux")]
pub use linux::GeheimnisProxy;
#[cfg(not(target_os = "linux"))]
pub use nicht_linux::GeheimnisProxy;
