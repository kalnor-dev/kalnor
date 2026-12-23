//! macOS-Backend: Laufende Apps und Fenster ueber `NSWorkspace` und die Accessibility-API
//! (`AXUIElement` aus `ApplicationServices`), Hintergrund-Bedienung ueber `AXUIElement`.
//!
//! Es gibt unter macOS nur den Hintergrund-Weg (`modus=hintergrund`). Alle Pixel-Werkzeuge
//! lehnen ab. Das Apple-Menue (Neustart, Ausschalten, Sofort beenden) wird beim Lesen des Baums
//! ausgefiltert und erscheint nie. Passwortfelder (`AXSecureTextField` oder Name/Rolle) werden
//! weder gelesen noch beschrieben.

#![allow(unsafe_code, non_upper_case_globals)]

use std::ptr;

use accessibility_sys::{
    AXIsProcessTrusted, AXUIElementCopyActionNames, AXUIElementCopyAttributeValue,
    AXUIElementCreateApplication, AXUIElementGetTypeID, AXUIElementIsAttributeSettable,
    AXUIElementPerformAction, AXUIElementRef, AXUIElementSetAttributeValue,
    AXUIElementSetMessagingTimeout, kAXChildrenAttribute, kAXDescriptionAttribute,
    kAXEnabledAttribute, kAXErrorSuccess, kAXExpandedAttribute, kAXFocusedAttribute,
    kAXHiddenAttribute, kAXMainAttribute, kAXMinimizedAttribute, kAXRoleAttribute,
    kAXSelectedAttribute, kAXSubroleAttribute, kAXTitleAttribute, kAXValueAttribute,
    kAXWindowsAttribute,
};
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFGetTypeID, CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use objc2::msg_send;
use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};

use crate::a11y::{
    App, Grenzen, Knoten, MAX_KINDER, MAX_TEXT, ROLLE_PASSWORT, bereinigt, ist_passwort,
};
use crate::fehler::{Ergebnis, fehler};
use crate::fenster::Fenster;
use crate::knoten_id::KnotenId;
use crate::sitzung::{Achse, Backend, Frame, Strom};

const NUR_HINTERGRUND: &str =
    "Pixel-Modus wird unter macOS nicht unterstuetzt (nur modus=hintergrund)";

/// RAII-Huellen fuer `AXUIElementRef` (`CFRelease` beim Drop).
struct AxElement(AXUIElementRef);

impl AxElement {
    fn create_app(pid: i32) -> Option<Self> {
        // SAFETY: Calling macOS Accessibility C API with a valid non-negative PID; null return is checked.
        let r = unsafe { AXUIElementCreateApplication(pid) };
        if r.is_null() {
            None
        } else {
            // SAFETY: macOS Accessibility/CoreFoundation FFI call with validated live handles and stack buffers.
            unsafe {
                let _ = AXUIElementSetMessagingTimeout(r, 2.0);
            }
            Some(Self(r))
        }
    }

    fn retain(r: AXUIElementRef) -> Option<Self> {
        if r.is_null() {
            None
        } else {
            // SAFETY: macOS Accessibility/CoreFoundation FFI call with validated live handles and stack buffers.
            unsafe {
                core_foundation::base::CFRetain(r.cast());
            }
            Some(Self(r))
        }
    }

    fn raw(&self) -> AXUIElementRef {
        self.0
    }
}

impl Drop for AxElement {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: macOS Accessibility/CoreFoundation FFI call with validated live handles and stack buffers.
            unsafe {
                CFRelease(self.0.cast());
            }
        }
    }
}

fn ax_attr(el: AXUIElementRef, attr: &str) -> Option<CFType> {
    let key = CFString::new(attr);
    let mut out: CFTypeRef = ptr::null();
    // SAFETY: `el` is a valid AXUIElementRef, `key` is a live CFString, and `out` is a valid stack pointer.
    let err = unsafe { AXUIElementCopyAttributeValue(el, key.as_concrete_TypeRef(), &raw mut out) };
    if err == kAXErrorSuccess && !out.is_null() {
        // SAFETY: CoreFoundation object returned with create rule (`kAXErrorSuccess` and non-null checked).
        Some(unsafe { CFType::wrap_under_create_rule(out) })
    } else {
        None
    }
}

fn ax_string(el: AXUIElementRef, attr: &str) -> Option<String> {
    ax_attr(el, attr)?
        .downcast_into::<CFString>()
        .map(|s| s.to_string())
}

fn ax_bool(el: AXUIElementRef, attr: &str) -> Option<bool> {
    ax_attr(el, attr)?
        .downcast_into::<CFBoolean>()
        .map(bool::from)
}

fn ax_wert_text(el: AXUIElementRef) -> (Option<String>, bool) {
    let Some(v) = ax_attr(el, kAXValueAttribute) else {
        return (None, false);
    };
    if let Some(s) = v.downcast::<CFString>() {
        let t: String = s.to_string().chars().take(MAX_TEXT).collect();
        return ((!(t.is_empty())).then_some(t), false);
    }
    if let Some(n) = v.downcast::<CFNumber>() {
        if let Some(f) = n.to_f64() {
            return (Some(f.to_string()), true);
        }
        if let Some(i) = n.to_i64() {
            return (Some(i.to_string()), true);
        }
    }
    if let Some(b) = v.downcast::<CFBoolean>() {
        return (Some(bool::from(b).to_string()), false);
    }
    (None, false)
}

fn ax_setzbar(el: AXUIElementRef, attr: &str) -> bool {
    let key = CFString::new(attr);
    let mut settable: u8 = 0;
    let err =
        // SAFETY: `el` is a valid AXUIElementRef, `key` is a live CFString, and `settable` is a valid stack pointer.
        unsafe { AXUIElementIsAttributeSettable(el, key.as_concrete_TypeRef(), &raw mut settable) };
    err == kAXErrorSuccess && settable != 0
}

fn ax_element_liste(el: AXUIElementRef, attr: &str) -> Vec<AxElement> {
    let Some(wert) = ax_attr(el, attr) else {
        return Vec::new();
    };
    let Some(arr) = wert.downcast_into::<CFArray>() else {
        return Vec::new();
    };
    let mut aus = Vec::new();
    for item in arr.iter() {
        let ptr = (*item) as AXUIElementRef;
        if !ptr.is_null()
            // SAFETY: `ptr` is checked non-null and originates from a CFArray element.
            && unsafe { CFGetTypeID(ptr.cast()) == AXUIElementGetTypeID() }
            && let Some(kind) = AxElement::retain(ptr)
        {
            aus.push(kind);
        }
    }
    aus
}

/// Ist das Element das Apple-Menue (Neustart, Ausschalten, Sofort beenden)?
fn ist_apple_menue(el: AXUIElementRef) -> bool {
    let rolle = ax_string(el, kAXRoleAttribute).unwrap_or_default();
    if !matches!(rolle.as_str(), "AXMenuBarItem" | "AXMenu") {
        return false;
    }
    let titel = ax_string(el, kAXTitleAttribute).unwrap_or_default();
    let beschr = ax_string(el, kAXDescriptionAttribute).unwrap_or_default();
    let pruef = |s: &str| {
        let t = s.trim();
        t.eq_ignore_ascii_case("apple") || t.contains('\u{f8ff}')
    };
    pruef(&titel) || pruef(&beschr)
}

fn sichtbare_kinder(el: AXUIElementRef) -> Vec<AxElement> {
    let mut aus = Vec::new();
    for kind in ax_element_liste(el, kAXChildrenAttribute) {
        if ist_apple_menue(kind.raw()) {
            continue;
        }
        if ax_bool(kind.raw(), kAXHiddenAttribute) == Some(true) {
            continue;
        }
        aus.push(kind);
        if aus.len() >= MAX_KINDER {
            break;
        }
    }
    aus
}

/// Liefert `(anzeige_name, ax_aktions_name)` fuer `el`.
fn ax_aktionen(el: AXUIElementRef) -> Vec<(String, String)> {
    let mut raw_arr: CFArrayRef = ptr::null();
    // SAFETY: `el` is a valid AXUIElementRef and `raw_arr` is a valid stack pointer.
    let err = unsafe { AXUIElementCopyActionNames(el, &raw mut raw_arr) };
    if err != kAXErrorSuccess || raw_arr.is_null() {
        return Vec::new();
    }
    // SAFETY: CoreFoundation object returned with create rule (`kAXErrorSuccess` and non-null checked).
    let arr: CFArray<CFString> = unsafe { TCFType::wrap_under_create_rule(raw_arr) };
    let mut aus = Vec::new();
    for item in arr.iter() {
        let ax_name = item.to_string();
        let kurz = ax_name
            .strip_prefix("AX")
            .unwrap_or(&ax_name)
            .trim()
            .to_lowercase();
        if !kurz.is_empty() {
            aus.push((kurz, ax_name));
        }
    }
    aus
}

fn rollen_und_name(el: AXUIElementRef) -> (u32, String, String) {
    let sub = ax_string(el, kAXSubroleAttribute).unwrap_or_default();
    let rolle_roh = ax_string(el, kAXRoleAttribute).unwrap_or_else(|| "AXElement".to_owned());
    let (rolle_nr, rolle) = if sub == "AXSecureTextField" {
        (ROLLE_PASSWORT, sub)
    } else {
        (0, rolle_roh)
    };
    let name = ax_string(el, kAXTitleAttribute)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| ax_string(el, kAXDescriptionAttribute).filter(|s| !s.trim().is_empty()))
        .unwrap_or_default();
    (rolle_nr, rolle, name)
}

fn knoten_eigenschaften(el: AXUIElementRef, kid: &KnotenId) -> Knoten {
    let (rolle_nr, rolle, name) = rollen_und_name(el);
    let geheim = ist_passwort(rolle_nr, &rolle, &name);

    let mut zustaende = Vec::new();
    if ax_bool(el, kAXEnabledAttribute) == Some(false) {
        zustaende.push("disabled".to_owned());
    }
    if ax_bool(el, kAXFocusedAttribute) == Some(true) {
        zustaende.push("focused".to_owned());
    }
    if ax_bool(el, kAXSelectedAttribute) == Some(true) {
        zustaende.push("selected".to_owned());
    }
    match ax_bool(el, kAXExpandedAttribute) {
        Some(true) => zustaende.push("expanded".to_owned()),
        Some(false) => zustaende.push("collapsed".to_owned()),
        None => {}
    }

    let aktionen: Vec<String> = if geheim {
        Vec::new()
    } else {
        ax_aktionen(el).into_iter().map(|(k, _)| k).collect()
    };

    let mut wert = None;
    let mut bearbeitbar = false;
    let mut wert_setzbar = false;
    if !geheim {
        let (w, ist_zahl) = ax_wert_text(el);
        wert = w;
        let setzbar = ax_setzbar(el, kAXValueAttribute);
        let text_rolle = matches!(
            rolle.as_str(),
            "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
        );
        let zahl_rolle = matches!(
            rolle.as_str(),
            "AXSlider" | "AXIncrementor" | "AXProgressIndicator" | "AXScrollBar"
        );
        if setzbar {
            if text_rolle {
                bearbeitbar = true;
                zustaende.push("editable".to_owned());
            }
            if zahl_rolle || ist_zahl {
                wert_setzbar = true;
            }
        } else if text_rolle {
            zustaende.push("read-only".to_owned());
        }
    }

    Knoten {
        id: kid.text(),
        rolle_nr,
        rolle,
        name,
        wert,
        zustaende,
        aktionen,
        bearbeitbar: bearbeitbar && !geheim,
        wert_setzbar: wert_setzbar && !geheim,
        kinder: Vec::new(),
    }
}

fn baum_rekursiv(el: AXUIElementRef, kid: &KnotenId, tiefe: usize, budget: &mut usize) -> Knoten {
    let mut k = knoten_eigenschaften(el, kid);
    if ist_passwort(k.rolle_nr, &k.rolle, &k.name) || tiefe == 0 || *budget == 0 {
        return k;
    }
    for (idx, kind) in sichtbare_kinder(el).into_iter().enumerate() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let (_, k_rolle, k_name) = rollen_und_name(kind.raw());
        let kind_id = kid.kind(u32::try_from(idx).unwrap_or(0), &k_rolle, &k_name);
        k.kinder
            .push(baum_rekursiv(kind.raw(), &kind_id, tiefe - 1, budget));
    }
    k
}

fn element_aufloesen(gebunden_pid: u32, id: &str) -> Ergebnis<(AxElement, Knoten)> {
    let kid = KnotenId::lesen(id).map_err(|e| fehler(e.to_string()))?;
    if kid.anker != u64::from(gebunden_pid) {
        return Err(fehler("Kennung gehoert nicht zur gebundenen App"));
    }
    let pid = i32::try_from(gebunden_pid).map_err(|_| fehler("ungueltige PID"))?;
    let mut akt = AxElement::create_app(pid)
        .ok_or_else(|| fehler("App ist ueber AXUIElement nicht erreichbar"))?;
    for &schritt in &kid.weg {
        let (rolle_nr, rolle, name) = rollen_und_name(akt.raw());
        if ist_passwort(rolle_nr, &rolle, &name) {
            return Err(fehler("Passwortfeld: nie gelesen oder beschrieben"));
        }
        let kinder = sichtbare_kinder(akt.raw());
        akt = kinder.into_iter().nth(schritt as usize).ok_or_else(|| {
            fehler(
                "Element nicht gefunden (Oberflaeche hat sich geaendert; desktop_baum neu abrufen)",
            )
        })?;
    }
    let k = knoten_eigenschaften(akt.raw(), &kid);
    if !kid.passt(&k.rolle, &k.name) {
        return Err(fehler(
            "Element hat sich verschoben (Pruefsumme passt nicht mehr; desktop_baum neu abrufen)",
        ));
    }
    Ok((akt, k))
}

/// Alle sichtbaren Apps und ihre AX-Fenster unter macOS.
pub fn fenster_liste() -> Ergebnis<Vec<Fenster>> {
    let ws = NSWorkspace::sharedWorkspace();
    let apps = ws.runningApplications();
    // SAFETY: Stateless macOS Accessibility permission query with no pointer arguments.
    let ax_ok = unsafe { AXIsProcessTrusted() };
    let mut liste = Vec::new();

    for i in 0..apps.count() {
        let app = apps.objectAtIndex(i);
        if app.isTerminated() {
            continue;
        }
        // SAFETY: `app` is a live NSRunningApplication; `processIdentifier` returns `i32`.
        let pid: i32 = unsafe { msg_send![&*app, processIdentifier] };
        if pid <= 0 {
            continue;
        }
        let Some(bundle) = app
            .bundleIdentifier()
            .map(|b| b.to_string().trim().to_lowercase())
            .filter(|b| !b.is_empty())
        else {
            continue;
        };
        let app_name = app
            .localizedName()
            .map(|n| n.to_string())
            .unwrap_or_else(|| bundle.clone());
        let app_aktiv = app.isActive();

        let mut hat_ax_fenster = false;
        if ax_ok && let Some(ax_app) = AxElement::create_app(pid) {
            let ax_fenster = ax_element_liste(ax_app.raw(), kAXWindowsAttribute);
            for (idx, w) in ax_fenster.into_iter().enumerate() {
                hat_ax_fenster = true;
                let titel = ax_string(w.raw(), kAXTitleAttribute)
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| app_name.clone());
                let minimiert = ax_bool(w.raw(), kAXMinimizedAttribute).unwrap_or(false);
                let main = ax_bool(w.raw(), kAXMainAttribute).unwrap_or(false)
                    || ax_bool(w.raw(), kAXFocusedAttribute).unwrap_or(false);
                liste.push(Fenster {
                    uuid: format!("{pid}:{idx}"),
                    klasse: bundle.clone(),
                    desktop: String::new(),
                    titel,
                    x: 0.0,
                    y: 0.0,
                    b: 1.0,
                    h: 1.0,
                    aktiv: app_aktiv && (main || idx == 0),
                    minimiert,
                    pid: pid as u32,
                });
            }
        }

        if !hat_ax_fenster
            && app.activationPolicy() == NSApplicationActivationPolicy::Regular
            && !app.isHidden()
        {
            liste.push(Fenster {
                uuid: format!("{pid}:0"),
                klasse: bundle,
                desktop: String::new(),
                titel: app_name,
                x: 0.0,
                y: 0.0,
                b: 1.0,
                h: 1.0,
                aktiv: app_aktiv,
                minimiert: false,
                pid: pid as u32,
            });
        }
    }
    Ok(liste)
}

#[derive(Default)]
pub struct MacOsBackend {
    gebunden_pid: Option<u32>,
}

impl MacOsBackend {
    #[must_use]
    pub fn neu() -> Self {
        Self::default()
    }

    fn pid(&self) -> Ergebnis<u32> {
        self.gebunden_pid
            .ok_or_else(|| fehler("keine App ueber AXUIElement gebunden"))
    }
}

impl Backend for MacOsBackend {
    async fn start(&mut self) -> Ergebnis<Strom> {
        Err(fehler(NUR_HINTERGRUND))
    }

    async fn fenster(&mut self) -> Ergebnis<Vec<Fenster>> {
        fenster_liste()
    }

    async fn aktivieren(&mut self, _uuid: &str) -> Ergebnis<()> {
        Err(fehler(NUR_HINTERGRUND))
    }

    async fn bild(&mut self) -> Ergebnis<Frame> {
        Err(fehler(NUR_HINTERGRUND))
    }

    async fn zeiger(&mut self, _x: f64, _y: f64) -> Ergebnis<()> {
        Err(fehler(NUR_HINTERGRUND))
    }

    async fn knopf(&mut self, _code: i32, _gedrueckt: bool) -> Ergebnis<()> {
        Err(fehler(NUR_HINTERGRUND))
    }

    async fn taste(&mut self, _keysym: i32, _gedrueckt: bool) -> Ergebnis<()> {
        Err(fehler(NUR_HINTERGRUND))
    }

    async fn rad(&mut self, _achse: Achse, _schritte: i32) -> Ergebnis<()> {
        Err(fehler(NUR_HINTERGRUND))
    }

    async fn ende(&mut self) {
        self.gebunden_pid = None;
    }

    fn id_pruefen(&self, id: &str) -> Result<(), crate::knoten_id::NodeIdError> {
        KnotenId::lesen(id).map(|_| ())
    }

    async fn a11y_binden(&mut self, app_id: &str, fenster: &[Fenster]) -> Ergebnis<App> {
        // SAFETY: Stateless macOS Accessibility permission query with no pointer arguments.
        if !unsafe { AXIsProcessTrusted() } {
            return Err(fehler(
                "macOS-Bedienungshilfen (Accessibility) sind fuer Kalnor nicht freigegeben \
                 (Systemeinstellungen -> Datenschutz & Sicherheit -> Bedienungshilfen)",
            ));
        }
        let f = fenster
            .iter()
            .find(|f| f.hat_app_id(app_id) && f.pid != 0)
            .ok_or_else(|| {
                fehler(format!(
                    "kein Fenster der App '{app_id}' mit Prozesskennung gefunden"
                ))
            })?;
        let pid_i32 = i32::try_from(f.pid).map_err(|_| fehler("ungueltige PID"))?;
        let ax_app = AxElement::create_app(pid_i32)
            .ok_or_else(|| fehler(format!("App '{app_id}' ueber AXUIElement nicht erreichbar")))?;
        if ax_string(ax_app.raw(), kAXRoleAttribute).is_none() {
            return Err(fehler(format!(
                "App '{app_id}' antwortet nicht auf Accessibility-Abfragen"
            )));
        }
        let name = ax_string(ax_app.raw(), kAXTitleAttribute)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| f.titel.clone());
        self.gebunden_pid = Some(f.pid);
        Ok(App {
            name: bereinigt(&name, 80),
            pid: f.pid,
        })
    }

    async fn a11y_baum(&mut self, wurzel: Option<&str>, g: Grenzen) -> Ergebnis<Knoten> {
        let pid = self.pid()?;
        let mut budget = g.knoten;
        if let Some(w) = wurzel {
            let (el, _) = element_aufloesen(pid, w)?;
            let kid = KnotenId::lesen(w).map_err(|e| fehler(e.to_string()))?;
            return Ok(baum_rekursiv(el.raw(), &kid, g.tiefe, &mut budget));
        }
        let pid_i32 = i32::try_from(pid).map_err(|_| fehler("ungueltige PID"))?;
        let ax_app = AxElement::create_app(pid_i32)
            .ok_or_else(|| fehler("App ist ueber AXUIElement nicht erreichbar"))?;
        let (_, rolle, name) = rollen_und_name(ax_app.raw());
        let kid = KnotenId::neu(u64::from(pid), Vec::new(), &rolle, &name);
        Ok(baum_rekursiv(ax_app.raw(), &kid, g.tiefe, &mut budget))
    }

    async fn a11y_knoten(&mut self, id: &str) -> Ergebnis<Knoten> {
        let pid = self.pid()?;
        let (_, k) = element_aufloesen(pid, id)?;
        Ok(k)
    }

    async fn a11y_aktion(&mut self, id: &str, index: usize) -> Ergebnis<bool> {
        let pid = self.pid()?;
        let (el, k) = element_aufloesen(pid, id)?;
        if ist_passwort(k.rolle_nr, &k.rolle, &k.name) {
            return Err(fehler("Passwortfeld: nie gelesen oder beschrieben"));
        }
        let aktionen = ax_aktionen(el.raw());
        let Some((_, ax_name)) = aktionen.get(index) else {
            return Err(fehler("Aktionsindex ungueltig"));
        };
        let cf_action: CFString = CFString::new(ax_name);
        let action_ref: CFStringRef = cf_action.as_concrete_TypeRef();
        // SAFETY: `el.raw()` is a live AXUIElementRef and `action_ref` is a live CFStringRef.
        let err = unsafe { AXUIElementPerformAction(el.raw(), action_ref) };
        Ok(err == kAXErrorSuccess)
    }

    async fn a11y_text_setzen(&mut self, id: &str, text: &str) -> Ergebnis<bool> {
        let pid = self.pid()?;
        let (el, k) = element_aufloesen(pid, id)?;
        if ist_passwort(k.rolle_nr, &k.rolle, &k.name) {
            return Err(fehler("Passwortfeld: nie gelesen oder beschrieben"));
        }
        if !ax_setzbar(el.raw(), kAXValueAttribute) {
            return Err(fehler("Element ist nicht bearbeitbar"));
        }
        let attr = CFString::new(kAXValueAttribute);
        let val = CFString::new(text);
        // SAFETY: macOS Accessibility/CoreFoundation FFI call with validated live handles and stack buffers.
        let err = unsafe {
            AXUIElementSetAttributeValue(el.raw(), attr.as_concrete_TypeRef(), val.as_CFTypeRef())
        };
        Ok(err == kAXErrorSuccess)
    }

    async fn a11y_wert_setzen(&mut self, id: &str, wert: f64) -> Ergebnis<()> {
        let pid = self.pid()?;
        let (el, k) = element_aufloesen(pid, id)?;
        if ist_passwort(k.rolle_nr, &k.rolle, &k.name) {
            return Err(fehler("Passwortfeld: nie gelesen oder beschrieben"));
        }
        if !ax_setzbar(el.raw(), kAXValueAttribute) {
            return Err(fehler("Element hat keinen setzbaren Wert"));
        }
        let attr = CFString::new(kAXValueAttribute);
        let val = CFNumber::from(wert);
        // SAFETY: macOS Accessibility/CoreFoundation FFI call with validated live handles and stack buffers.
        let err = unsafe {
            AXUIElementSetAttributeValue(el.raw(), attr.as_concrete_TypeRef(), val.as_CFTypeRef())
        };
        if err == kAXErrorSuccess {
            Ok(())
        } else {
            Err(fehler(format!(
                "AXUIElementSetAttributeValue: Fehler {err}"
            )))
        }
    }
}
