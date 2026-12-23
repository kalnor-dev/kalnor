//! Echte Anbindung: Portal RemoteDesktop + ScreenCast in einer Sitzung, KWin fuer
//! die Fensterliste, PipeWire fuer das Bild. Ohne Restore-Token: jede Sitzung
//! braucht die Zustimmung im KDE-Dialog (Fenster oder Bildschirm).

use std::time::Duration;

use ashpd::desktop::PersistMode;
use ashpd::desktop::Session;
use ashpd::desktop::remote_desktop::{Axis, DeviceType, KeyState, RemoteDesktop};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};

use crate::a11y::{App, Grenzen, Knoten};
use crate::atspi::Atspi;
use crate::fehler::{Ergebnis, fehler};
use crate::fenster::Fenster;
use crate::grab;
use crate::kwin::Kwin;
use crate::sitzung::{Achse, Backend, Frame, Quelle, Strom};

/// Wie lange der Mensch fuer den Dialog hat.
const DIALOG_FRIST: Duration = Duration::from_secs(120);

struct Offen {
    rd: RemoteDesktop,
    sc: Screencast,
    session: Session<RemoteDesktop>,
    knoten: u32,
}

/// Linux-Backend ueber XDG-Portal (RemoteDesktop + ScreenCast), KWin und AT-SPI.
#[derive(Default)]
pub struct PortalBackend {
    kwin: Option<Kwin>,
    offen: Option<Offen>,
    a11y: Option<Atspi>,
}

fn pf(e: ashpd::Error) -> crate::fehler::Fehler {
    fehler(format!("Portal: {e}"))
}

impl PortalBackend {
    /// Erzeugt ein noch unverbundenes Portal-Backend.
    #[must_use]
    pub fn neu() -> Self {
        Self::default()
    }

    fn offen(&self) -> Ergebnis<&Offen> {
        self.offen
            .as_ref()
            .ok_or_else(|| fehler("keine Portalsitzung"))
    }

    async fn a11y(&mut self) -> Ergebnis<&mut Atspi> {
        if self.a11y.is_none() {
            self.a11y = Some(Atspi::verbinden().await?);
        }
        self.a11y.as_mut().ok_or_else(|| fehler("AT-SPI"))
    }

    async fn kwin(&mut self) -> Ergebnis<&mut Kwin> {
        if self.kwin.is_none() {
            self.kwin = Some(Kwin::verbinden().await?);
        }
        self.kwin.as_mut().ok_or_else(|| fehler("KWin"))
    }
}

impl Backend for PortalBackend {
    async fn start(&mut self) -> Ergebnis<Strom> {
        self.ende().await;
        let rd = RemoteDesktop::new().await.map_err(pf)?;
        let sc = Screencast::new().await.map_err(pf)?;
        let session = rd.create_session(Default::default()).await.map_err(pf)?;
        rd.select_devices(
            &session,
            ashpd::desktop::remote_desktop::SelectDevicesOptions::default()
                .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await
        .map_err(pf)?;
        sc.select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::EMBEDDED)
                .set_sources(SourceType::WINDOW)
                .set_multiple(false)
                .set_restore_token(None)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await
        .map_err(pf)?;
        // Sofort merken, damit ende() eine halb offene Sitzung schliessen kann.
        self.offen = Some(Offen {
            rd,
            sc,
            session,
            knoten: 0,
        });
        let o = self
            .offen
            .as_ref()
            .ok_or_else(|| fehler("keine Portalsitzung"))?;
        let gewaehlt = tokio::time::timeout(DIALOG_FRIST, async {
            o.rd.start(&o.session, None, Default::default())
                .await
                .map_err(pf)?
                .response()
                .map_err(pf)
        })
        .await
        .map_err(|_| fehler("Zustimmungsdialog nicht beantwortet (Frist)"))??;
        if !gewaehlt
            .devices()
            .contains(DeviceType::KEYBOARD | DeviceType::POINTER)
        {
            return Err(fehler("Tastatur und Zeiger nicht freigegeben"));
        }
        let strom = gewaehlt
            .streams()
            .first()
            .ok_or_else(|| fehler("kein Fenster freigegeben"))?;
        // KDE gibt bei RemoteDesktop+ScreenCast einen Bildschirm frei (MONITOR), keine
        // Fensterwahl. Monitor (oder fehlender Quelltyp mit Stromposition): der Server bindet
        // die Sitzung selbst an ein Fenster und schneidet zu (siehe sitzung.rs). Fenster wie
        // bisher; virtuelle Quellen werden abgelehnt.
        let (b, h) = strom
            .size()
            .ok_or_else(|| fehler("Strom ohne Groesse: Quelle nicht pruefbar"))?;
        let quelle = match (strom.source_type(), strom.position()) {
            (Some(SourceType::WINDOW), _) | (None, None) => Quelle::Fenster,
            (Some(SourceType::MONITOR) | None, Some((x, y))) => Quelle::Monitor {
                x: f64::from(x),
                y: f64::from(y),
            },
            (Some(SourceType::MONITOR), None) => {
                return Err(fehler(
                    "Bildschirmquelle ohne Stromposition: Fensterlage nicht berechenbar",
                ));
            }
            (Some(anders), _) => {
                return Err(fehler(format!(
                    "freigegebene Quelle nicht unterstuetzt ({anders:?})"
                )));
            }
        };
        let knoten = strom.pipe_wire_node_id();
        if let Some(o) = &mut self.offen {
            o.knoten = knoten;
        }
        Ok(Strom {
            breite: f64::from(b),
            hoehe: f64::from(h),
            quelle,
        })
    }

    async fn fenster(&mut self) -> Ergebnis<Vec<Fenster>> {
        self.kwin().await?.fenster().await
    }

    async fn aktivieren(&mut self, uuid: &str) -> Ergebnis<()> {
        self.kwin().await?.aktivieren(uuid).await
    }

    async fn bild(&mut self) -> Ergebnis<Frame> {
        let o = self.offen()?;
        let fd =
            o.sc.open_pipe_wire_remote(&o.session, Default::default())
                .await
                .map_err(pf)?;
        let knoten = o.knoten;
        tokio::task::spawn_blocking(move || grab::einzelbild(fd, knoten, Duration::from_secs(5)))
            .await
            .map_err(|e| fehler(format!("Grab-Thread: {e}")))?
    }

    async fn zeiger(&mut self, x: f64, y: f64) -> Ergebnis<()> {
        let o = self.offen()?;
        o.rd.notify_pointer_motion_absolute(&o.session, o.knoten, x, y, Default::default())
            .await
            .map_err(pf)
    }

    async fn knopf(&mut self, code: i32, gedrueckt: bool) -> Ergebnis<()> {
        let o = self.offen()?;
        let s = if gedrueckt {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        o.rd.notify_pointer_button(&o.session, code, s, Default::default())
            .await
            .map_err(pf)
    }

    async fn taste(&mut self, keysym: i32, gedrueckt: bool) -> Ergebnis<()> {
        let o = self.offen()?;
        let s = if gedrueckt {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        o.rd.notify_keyboard_keysym(&o.session, keysym, s, Default::default())
            .await
            .map_err(pf)
    }

    async fn rad(&mut self, achse: Achse, schritte: i32) -> Ergebnis<()> {
        let o = self.offen()?;
        let a = match achse {
            Achse::Vertikal => Axis::Vertical,
            Achse::Horizontal => Axis::Horizontal,
        };
        o.rd.notify_pointer_axis_discrete(&o.session, a, schritte, Default::default())
            .await
            .map_err(pf)
    }

    async fn ende(&mut self) {
        if let Some(o) = self.offen.take() {
            let _ = o.session.close().await;
        }
        if let Some(a) = &mut self.a11y {
            a.loesen();
        }
    }

    async fn a11y_binden(&mut self, app_id: &str, fenster: &[Fenster]) -> Ergebnis<App> {
        self.a11y().await?.binden(app_id, fenster).await
    }

    async fn a11y_baum(&mut self, wurzel: Option<&str>, g: Grenzen) -> Ergebnis<Knoten> {
        self.a11y().await?.baum(wurzel, g).await
    }

    async fn a11y_knoten(&mut self, id: &str) -> Ergebnis<Knoten> {
        self.a11y().await?.knoten(id).await
    }

    async fn a11y_aktion(&mut self, id: &str, index: usize) -> Ergebnis<bool> {
        self.a11y().await?.aktion(id, index).await
    }

    async fn a11y_text_setzen(&mut self, id: &str, text: &str) -> Ergebnis<bool> {
        self.a11y().await?.text_setzen(id, text).await
    }

    async fn a11y_wert_setzen(&mut self, id: &str, wert: f64) -> Ergebnis<()> {
        self.a11y().await?.wert_setzen(id, wert).await
    }
}
