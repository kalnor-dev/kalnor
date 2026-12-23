//! Windows-Backend: Fensterliste ueber Win32 (`EnumWindows`, DWM, Prozessname und AppUserModelID)
//! und Hintergrund-Bedienung ueber UI Automation (`IUIAutomation`).
//!
//! Es gibt unter Windows nur den Hintergrund-Weg (`modus=hintergrund`). Alle Pixel-Werkzeuge
//! lehnen ab. `applicationframehost.exe` (UWP-Rahmen) wird auf den eigentlichen Kindprozess der
//! Store-App aufgeloest; gelingt das nicht, bleibt der Rahmen stehen und ist ueber `FEST_WINDOWS`
//! gesperrt (fail-closed). Passwortfelder (`CurrentIsPassword` oder Name/Rolle) werden weder
//! gelesen noch beschrieben.

#![allow(unsafe_code, non_upper_case_globals)]

use std::collections::BTreeSet;
use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
    ExpandCollapseState_PartiallyExpanded, IUIAutomation, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationRangeValuePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, ToggleState_Indeterminate, ToggleState_On, UIA_ButtonControlTypeId,
    UIA_CONTROLTYPE_ID, UIA_CalendarControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_CustomControlTypeId, UIA_DataGridControlTypeId,
    UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_ExpandCollapsePatternId, UIA_GroupControlTypeId, UIA_HeaderControlTypeId,
    UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
    UIA_InvokePatternId, UIA_ListControlTypeId, UIA_ListItemControlTypeId,
    UIA_MenuBarControlTypeId, UIA_MenuControlTypeId, UIA_MenuItemControlTypeId,
    UIA_PaneControlTypeId, UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId,
    UIA_RangeValuePatternId, UIA_ScrollBarControlTypeId, UIA_SelectionItemPatternId,
    UIA_SeparatorControlTypeId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId,
    UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId, UIA_TabControlTypeId,
    UIA_TabItemControlTypeId, UIA_TableControlTypeId, UIA_TextControlTypeId,
    UIA_ThumbControlTypeId, UIA_TitleBarControlTypeId, UIA_TogglePatternId,
    UIA_ToolBarControlTypeId, UIA_ToolTipControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};
use windows::core::{BOOL, BSTR, Interface, PWSTR};

use crate::a11y::{
    App, Grenzen, Knoten, MAX_KINDER, MAX_TEXT, ROLLE_PASSWORT, bereinigt, ist_passwort,
};
use crate::fehler::{Ergebnis, fehler};
use crate::fenster::Fenster;
use crate::knoten_id::KnotenId;
use crate::plattform::{aumid_id, exe_id};
use crate::sitzung::{Achse, Backend, Frame, Strom};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetApplicationUserModelId(
        hprocess: HANDLE,
        applicationusermodelidlength: *mut u32,
        applicationusermodelid: *mut u16,
    ) -> i32;
}

const NUR_HINTERGRUND: &str =
    "Pixel-Modus wird unter Windows nicht unterstuetzt (nur modus=hintergrund)";

#[derive(Default)]
pub struct WindowsBackend {
    gebunden_app: Option<String>,
    gebunden_pids: BTreeSet<u32>,
    haupt_hwnd: Option<u64>,
}

impl WindowsBackend {
    #[must_use]
    pub fn neu() -> Self {
        Self::default()
    }

    fn sicherstellen_gebunden(&self) -> Ergebnis<(u64, &BTreeSet<u32>)> {
        let hwnd = self
            .haupt_hwnd
            .ok_or_else(|| fehler("keine App ueber UI Automation gebunden"))?;
        if self.gebunden_pids.is_empty() {
            return Err(fehler("keine App ueber UI Automation gebunden"));
        }
        Ok((hwnd, &self.gebunden_pids))
    }
}

fn uia_starten() -> Ergebnis<(IUIAutomation, IUIAutomationTreeWalker)> {
    // SAFETY: Win32/COM call on validated handles and stack buffers within this FFI boundary.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| fehler(format!("UI Automation CoCreateInstance: {e}")))?;
        let walker = uia
            .ControlViewWalker()
            .map_err(|e| fehler(format!("UI Automation ControlViewWalker: {e}")))?;
        Ok((uia, walker))
    }
}

fn fenster_titel(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: `hwnd` is enumerated by Win32 and `buf` is a live stack UTF-16 slice.
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn ist_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: Win32/COM UI Automation FFI call with validated live handles.
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast::<c_void>(),
            u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4),
        )
    };
    res.is_ok() && cloaked != 0
}

/// Liest `(exe_id, aumid_id)` eines Prozesses.
fn prozess_kennungen(pid: u32) -> (String, String) {
    if pid == 0 {
        return (String::new(), String::new());
    }
    // SAFETY: Win32 query handle opened with minimal read-only permission; error result handled.
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return (String::new(), String::new());
    };
    let mut pfad_buf = [0u16; 1024];
    let mut pfad_len = u32::try_from(pfad_buf.len()).unwrap_or(1024);
    // SAFETY: Win32/COM UI Automation FFI call with validated live handles.
    let exe = if unsafe {
        QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            PWSTR(pfad_buf.as_mut_ptr()),
            &raw mut pfad_len,
        )
    }
    .is_ok()
    {
        let n = (pfad_len as usize).min(pfad_buf.len());
        let roh = String::from_utf16_lossy(&pfad_buf[..n]);
        exe_id(&roh)
    } else {
        String::new()
    };

    let mut aumid_buf = [0u16; 256];
    let mut aumid_len = u32::try_from(aumid_buf.len()).unwrap_or(256);
    let aumid =
        // SAFETY: `h` is a valid process handle and `aumid_buf`/`aumid_len` match buffer capacity.
        if unsafe { GetApplicationUserModelId(h, &raw mut aumid_len, aumid_buf.as_mut_ptr()) } == 0
            && aumid_len > 0
        {
            let n = (aumid_len as usize).saturating_sub(1).min(aumid_buf.len());
            aumid_id(&String::from_utf16_lossy(&aumid_buf[..n]))
        } else {
            String::new()
        };

    // SAFETY: Win32/COM call on validated handles and stack buffers within this FFI boundary.
    unsafe {
        let _ = CloseHandle(h);
    }
    (exe, aumid)
}

struct KindSuch {
    host_pid: u32,
    gefunden_pid: u32,
}

unsafe extern "system" fn kind_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to the caller's live stack struct for the duration of the synchronous EnumWindows call.
    let such = unsafe { &mut *(lparam.0 as *mut KindSuch) };
    let mut pid: u32 = 0;
    // SAFETY: Win32/COM call on validated handles and stack buffers within this FFI boundary.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
    }
    if pid != 0 && pid != such.host_pid {
        such.gefunden_pid = pid;
        return BOOL(0);
    }
    BOOL(1)
}

/// Loest bei `applicationframehost.exe` den eigentlichen Store-App-Prozess auf.
/// Gelingt das nicht, bleibt `applicationframehost.exe` stehen (fail-closed).
fn fenster_prozess(hwnd: HWND, host_pid: u32) -> (u32, String, String) {
    let (exe, aumid) = prozess_kennungen(host_pid);
    if exe != "applicationframehost.exe" {
        return (host_pid, exe, aumid);
    }
    let mut such = KindSuch {
        host_pid,
        gefunden_pid: 0,
    };
    // SAFETY: Win32/COM call on validated handles and stack buffers within this FFI boundary.
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(kind_cb), LPARAM((&raw mut such) as isize));
    }
    if such.gefunden_pid != 0 {
        let (k_exe, k_aumid) = prozess_kennungen(such.gefunden_pid);
        if !k_exe.is_empty() || !k_aumid.is_empty() {
            return (such.gefunden_pid, k_exe, k_aumid);
        }
    }
    (host_pid, exe, aumid)
}

struct EnumKontext {
    vordergrund: HWND,
    liste: Vec<Fenster>,
}

unsafe extern "system" fn enum_fenster_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to the caller's live stack struct for the duration of the synchronous EnumWindows call.
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumKontext) };
    // SAFETY: Win32 window-state query taking a handle by value with no out-pointers.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || ist_cloaked(hwnd) {
        return BOOL(1);
    }
    // SAFETY: Win32 window-state query taking a handle by value with no out-pointers.
    let minimiert = unsafe { IsIconic(hwnd) }.as_bool();
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid stack `RECT` out-parameter.
    if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_err() {
        return BOOL(1);
    }
    let b = f64::from(rect.right - rect.left);
    let h = f64::from(rect.bottom - rect.top);
    if !minimiert && (b <= 0.0 || h <= 0.0) {
        return BOOL(1);
    }
    let mut host_pid: u32 = 0;
    // SAFETY: Win32/COM call on validated handles and stack buffers within this FFI boundary.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&raw mut host_pid));
    }
    if host_pid == 0 {
        return BOOL(1);
    }
    let (pid, klasse, desktop) = fenster_prozess(hwnd, host_pid);
    if klasse.is_empty() && desktop.is_empty() {
        return BOOL(1);
    }
    let titel = fenster_titel(hwnd);
    let anker = hwnd.0 as usize as u64;
    ctx.liste.push(Fenster {
        uuid: format!("{anker:x}"),
        klasse,
        desktop,
        titel,
        x: f64::from(rect.left),
        y: f64::from(rect.top),
        b: b.max(0.0),
        h: h.max(0.0),
        aktiv: hwnd == ctx.vordergrund,
        minimiert,
        pid,
    });
    BOOL(1)
}

/// Alle sichtbaren Top-Level-Fenster unter Windows.
pub fn fenster_liste() -> Ergebnis<Vec<Fenster>> {
    let mut ctx = EnumKontext {
        // SAFETY: Win32 window-state query taking a handle by value with no out-pointers.
        vordergrund: unsafe { GetForegroundWindow() },
        liste: Vec::new(),
    };
    // SAFETY: Win32/COM call on validated handles and stack buffers within this FFI boundary.
    unsafe {
        EnumWindows(Some(enum_fenster_cb), LPARAM((&raw mut ctx) as isize))
            .map_err(|e| fehler(format!("EnumWindows: {e}")))?;
    }
    Ok(ctx.liste)
}

fn rollen_name(ct: UIA_CONTROLTYPE_ID, el: &IUIAutomationElement) -> String {
    let fest = match ct {
        UIA_ButtonControlTypeId => "Button",
        UIA_CalendarControlTypeId => "Calendar",
        UIA_CheckBoxControlTypeId => "CheckBox",
        UIA_ComboBoxControlTypeId => "ComboBox",
        UIA_EditControlTypeId => "Edit",
        UIA_HyperlinkControlTypeId => "Hyperlink",
        UIA_ImageControlTypeId => "Image",
        UIA_ListItemControlTypeId => "ListItem",
        UIA_ListControlTypeId => "List",
        UIA_MenuControlTypeId => "Menu",
        UIA_MenuBarControlTypeId => "MenuBar",
        UIA_MenuItemControlTypeId => "MenuItem",
        UIA_ProgressBarControlTypeId => "ProgressBar",
        UIA_RadioButtonControlTypeId => "RadioButton",
        UIA_ScrollBarControlTypeId => "ScrollBar",
        UIA_SliderControlTypeId => "Slider",
        UIA_SpinnerControlTypeId => "Spinner",
        UIA_StatusBarControlTypeId => "StatusBar",
        UIA_TabControlTypeId => "Tab",
        UIA_TabItemControlTypeId => "TabItem",
        UIA_TextControlTypeId => "Text",
        UIA_ToolBarControlTypeId => "ToolBar",
        UIA_ToolTipControlTypeId => "ToolTip",
        UIA_TreeControlTypeId => "Tree",
        UIA_TreeItemControlTypeId => "TreeItem",
        UIA_CustomControlTypeId => "Custom",
        UIA_GroupControlTypeId => "Group",
        UIA_ThumbControlTypeId => "Thumb",
        UIA_DataGridControlTypeId => "DataGrid",
        UIA_DataItemControlTypeId => "DataItem",
        UIA_DocumentControlTypeId => "Document",
        UIA_SplitButtonControlTypeId => "SplitButton",
        UIA_WindowControlTypeId => "Window",
        UIA_PaneControlTypeId => "Pane",
        UIA_HeaderControlTypeId => "Header",
        UIA_HeaderItemControlTypeId => "HeaderItem",
        UIA_TableControlTypeId => "Table",
        UIA_TitleBarControlTypeId => "TitleBar",
        UIA_SeparatorControlTypeId => "Separator",
        _ => "",
    };
    if !fest.is_empty() {
        return fest.to_owned();
    }
    // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
    unsafe { el.CurrentLocalizedControlType() }
        .map(|b| String::from_utf16_lossy(&b))
        .unwrap_or_else(|_| "Control".to_owned())
}

fn pattern<T: Interface>(
    el: &IUIAutomationElement,
    id: windows::Win32::UI::Accessibility::UIA_PATTERN_ID,
) -> Option<T> {
    // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
    let unk = unsafe { el.GetCurrentPattern(id) }.ok()?;
    unk.cast::<T>().ok()
}

fn sichtbare_kinder(
    walker: &IUIAutomationTreeWalker,
    el: &IUIAutomationElement,
    erlaubte_pids: &BTreeSet<u32>,
) -> Vec<IUIAutomationElement> {
    let mut aus = Vec::new();
    // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
    let mut akt = unsafe { walker.GetFirstChildElement(el) }.ok();
    while let Some(kind) = akt {
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        let naechstes = unsafe { walker.GetNextSiblingElement(&kind) }.ok();
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        let pid = unsafe { kind.CurrentProcessId() }.unwrap_or(0);
        let pid_ok = pid > 0 && erlaubte_pids.contains(&(pid as u32));
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        let offscreen = unsafe { kind.CurrentIsOffscreen() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if pid_ok && !offscreen {
            aus.push(kind);
            if aus.len() >= MAX_KINDER {
                break;
            }
        }
        akt = naechstes;
    }
    aus
}

fn schutz_aktiv(wert: windows::core::Result<BOOL>) -> bool {
    wert.map_or(true, |b| b.as_bool())
}

fn element_rollen_info(el: &IUIAutomationElement) -> (u32, String, String) {
    // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
    let ct = unsafe { el.CurrentControlType() }.unwrap_or_default();
    let rolle = rollen_name(ct, el);
    // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
    let name = unsafe { el.CurrentName() }
        .map(|b| String::from_utf16_lossy(&b))
        .unwrap_or_default();
    // Bei unpruefbaren UIA-Eigenschaften keine Werte oder Aktionen freigeben.
    // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
    let pw = schutz_aktiv(unsafe { el.CurrentIsPassword() });
    let rolle_nr = if pw { ROLLE_PASSWORT } else { 0 };
    (rolle_nr, rolle, name)
}

fn knoten_eigenschaften(el: &IUIAutomationElement, kid: &KnotenId) -> Knoten {
    let (rolle_nr, rolle, name) = element_rollen_info(el);
    let geheim = ist_passwort(rolle_nr, &rolle, &name);

    let mut zustaende = Vec::new();
    // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
    let enabled = unsafe { el.CurrentIsEnabled() }
        .map(|b| b.as_bool())
        .unwrap_or(true);
    if !enabled {
        zustaende.push("disabled".to_owned());
    }
    // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
    if unsafe { el.CurrentHasKeyboardFocus() }
        .map(|b| b.as_bool())
        .unwrap_or(false)
    {
        zustaende.push("focused".to_owned());
    }

    let mut aktionen = Vec::new();
    if pattern::<IUIAutomationInvokePattern>(el, UIA_InvokePatternId).is_some() {
        aktionen.push("invoke".to_owned());
    }
    if let Some(tog) = pattern::<IUIAutomationTogglePattern>(el, UIA_TogglePatternId) {
        zustaende.push("checkable".to_owned());
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        if let Ok(st) = unsafe { tog.CurrentToggleState() } {
            if st == ToggleState_On {
                zustaende.push("checked".to_owned());
            } else if st == ToggleState_Indeterminate {
                zustaende.push("indeterminate".to_owned());
            }
        }
        aktionen.push("toggle".to_owned());
    }
    if let Some(sel) = pattern::<IUIAutomationSelectionItemPattern>(el, UIA_SelectionItemPatternId)
    {
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        if unsafe { sel.CurrentIsSelected() }
            .map(|b| b.as_bool())
            .unwrap_or(false)
        {
            zustaende.push("selected".to_owned());
        }
        aktionen.push("select".to_owned());
    }
    if let Some(exp) =
        pattern::<IUIAutomationExpandCollapsePattern>(el, UIA_ExpandCollapsePatternId)
    {
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        if let Ok(st) = unsafe { exp.CurrentExpandCollapseState() } {
            if st == ExpandCollapseState_Expanded || st == ExpandCollapseState_PartiallyExpanded {
                zustaende.push("expanded".to_owned());
            } else if st == ExpandCollapseState_Collapsed {
                zustaende.push("collapsed".to_owned());
            }
        }
        aktionen.push("expand".to_owned());
        aktionen.push("collapse".to_owned());
    }

    let mut wert = None;
    let mut bearbeitbar = false;
    let mut wert_setzbar = false;

    if !geheim {
        if let Some(vp) = pattern::<IUIAutomationValuePattern>(el, UIA_ValuePatternId) {
            // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
            let ro = schutz_aktiv(unsafe { vp.CurrentIsReadOnly() });
            if ro {
                zustaende.push("read-only".to_owned());
            } else {
                zustaende.push("editable".to_owned());
                bearbeitbar = true;
            }
            // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
            if let Ok(v) = unsafe { vp.CurrentValue() } {
                let s: String = String::from_utf16_lossy(&v)
                    .chars()
                    .take(MAX_TEXT)
                    .collect();
                if !s.is_empty() {
                    wert = Some(s);
                }
            }
        }
        if let Some(rv) = pattern::<IUIAutomationRangeValuePattern>(el, UIA_RangeValuePatternId) {
            // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
            let ro = schutz_aktiv(unsafe { rv.CurrentIsReadOnly() });
            if !ro {
                wert_setzbar = true;
            }
            if wert.is_none()
                // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
                && let Ok(v) = unsafe { rv.CurrentValue() }
            {
                wert = Some(v.to_string());
            }
        }
    }

    if geheim {
        aktionen.clear();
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

fn baum_rekursiv(
    walker: &IUIAutomationTreeWalker,
    el: &IUIAutomationElement,
    kid: &KnotenId,
    tiefe: usize,
    budget: &mut usize,
    erlaubte_pids: &BTreeSet<u32>,
) -> Knoten {
    let mut k = knoten_eigenschaften(el, kid);
    if ist_passwort(k.rolle_nr, &k.rolle, &k.name) || tiefe == 0 || *budget == 0 {
        return k;
    }
    let kinder = sichtbare_kinder(walker, el, erlaubte_pids);
    for (idx, kind_el) in kinder.into_iter().enumerate() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        let ct = unsafe { kind_el.CurrentControlType() }.unwrap_or_default();
        let k_rolle = rollen_name(ct, &kind_el);
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        let k_name = unsafe { kind_el.CurrentName() }
            .map(|b| String::from_utf16_lossy(&b))
            .unwrap_or_default();
        let kind_id = kid.kind(u32::try_from(idx).unwrap_or(0), &k_rolle, &k_name);
        k.kinder.push(baum_rekursiv(
            walker,
            &kind_el,
            &kind_id,
            tiefe - 1,
            budget,
            erlaubte_pids,
        ));
    }
    k
}

fn fenster_walk_pids(hwnd: HWND, erlaubte_pids: &BTreeSet<u32>) -> Ergebnis<BTreeSet<u32>> {
    let mut host_pid: u32 = 0;
    // SAFETY: Win32/COM call on validated handles and stack buffers within this FFI boundary.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&raw mut host_pid));
    }
    if host_pid == 0 {
        return Err(fehler("Fenster der Kennung existiert nicht mehr"));
    }
    let (eff_pid, _, _) = fenster_prozess(hwnd, host_pid);
    if !erlaubte_pids.contains(&eff_pid) {
        return Err(fehler("Kennung gehoert nicht zur gebundenen App"));
    }
    let mut walk_pids = erlaubte_pids.clone();
    walk_pids.insert(host_pid);
    Ok(walk_pids)
}

fn element_aufloesen(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    id: &str,
    haupt_anker: u64,
    erlaubte_pids: &BTreeSet<u32>,
) -> Ergebnis<(IUIAutomationElement, Knoten)> {
    let kid = KnotenId::lesen(id).map_err(|e| fehler(e.to_string()))?;
    if kid.anker != haupt_anker {
        return Err(fehler("Kennung gehoert nicht zum gebundenen Fenster"));
    }
    let hwnd = HWND(haupt_anker as usize as *mut c_void);
    let walk_pids = fenster_walk_pids(hwnd, erlaubte_pids)?;

    // SAFETY: `uia` is a live COM `IUIAutomation` interface; error result is handled cleanly.
    let mut akt = unsafe { uia.ElementFromHandle(hwnd) }
        .map_err(|e| fehler(format!("UI Automation ElementFromHandle: {e}")))?;
    for &schritt in &kid.weg {
        let (rolle_nr, rolle, name) = element_rollen_info(&akt);
        if ist_passwort(rolle_nr, &rolle, &name) {
            return Err(fehler("Passwortfeld: nie gelesen oder beschrieben"));
        }
        let kinder = sichtbare_kinder(walker, &akt, &walk_pids);
        akt = kinder.into_iter().nth(schritt as usize).ok_or_else(|| {
            fehler(
                "Element nicht gefunden (Oberflaeche hat sich geaendert; desktop_baum neu abrufen)",
            )
        })?;
    }
    let k = knoten_eigenschaften(&akt, &kid);
    if !kid.passt(&k.rolle, &k.name) {
        return Err(fehler(
            "Element hat sich verschoben (Pruefsumme passt nicht mehr; desktop_baum neu abrufen)",
        ));
    }
    Ok((akt, k))
}

impl Backend for WindowsBackend {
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
        self.gebunden_app = None;
        self.gebunden_pids.clear();
        self.haupt_hwnd = None;
    }

    fn id_pruefen(&self, id: &str) -> Result<(), crate::knoten_id::NodeIdError> {
        KnotenId::lesen(id).map(|_| ())
    }

    async fn a11y_binden(&mut self, app_id: &str, fenster: &[Fenster]) -> Ergebnis<App> {
        let treffer: Vec<&Fenster> = fenster
            .iter()
            .filter(|f| f.hat_app_id(app_id) && f.pid != 0)
            .collect();
        if treffer.is_empty() {
            return Err(fehler(format!(
                "kein Fenster der App '{app_id}' mit Prozesskennung gefunden"
            )));
        }
        let haupt = treffer
            .iter()
            .copied()
            .find(|f| f.aktiv && !f.minimiert)
            .or_else(|| treffer.iter().copied().find(|f| !f.minimiert))
            .unwrap_or(treffer[0]);
        let anker = u64::from_str_radix(&haupt.uuid, 16)
            .map_err(|_| fehler("ungueltige Fenster-Kennung"))?;
        let (uia, _) = uia_starten()?;
        let hwnd = HWND(anker as usize as *mut c_void);
        // SAFETY: `uia` is a live COM `IUIAutomation` interface; error result is handled cleanly.
        let _ = unsafe { uia.ElementFromHandle(hwnd) }.map_err(|e| {
            fehler(format!(
                "App '{app_id}' ueber UI Automation nicht erreichbar: {e}"
            ))
        })?;

        let pids: BTreeSet<u32> = treffer.iter().map(|f| f.pid).collect();
        self.gebunden_app = Some(app_id.to_owned());
        self.gebunden_pids = pids;
        self.haupt_hwnd = Some(anker);
        let name = if haupt.titel.trim().is_empty() {
            app_id.to_owned()
        } else {
            bereinigt(&haupt.titel, 80)
        };
        Ok(App {
            name,
            pid: haupt.pid,
        })
    }

    async fn a11y_baum(&mut self, wurzel: Option<&str>, g: Grenzen) -> Ergebnis<Knoten> {
        let (haupt_anker, pids) = self.sicherstellen_gebunden()?;
        let pids = pids.clone();
        let (uia, walker) = uia_starten()?;
        let mut budget = g.knoten;
        let hwnd = HWND(haupt_anker as usize as *mut c_void);
        if let Some(w) = wurzel {
            let (el, _) = element_aufloesen(&uia, &walker, w, haupt_anker, &pids)?;
            let walk_pids = fenster_walk_pids(hwnd, &pids)?;
            let kid = KnotenId::lesen(w).map_err(|e| fehler(e.to_string()))?;
            return Ok(baum_rekursiv(
                &walker,
                &el,
                &kid,
                g.tiefe,
                &mut budget,
                &walk_pids,
            ));
        }
        let walk_pids = fenster_walk_pids(hwnd, &pids)?;
        // SAFETY: `uia` is a live COM `IUIAutomation` interface; error result is handled cleanly.
        let el = unsafe { uia.ElementFromHandle(hwnd) }
            .map_err(|e| fehler(format!("UI Automation ElementFromHandle: {e}")))?;
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        let ct = unsafe { el.CurrentControlType() }.unwrap_or_default();
        let rolle = rollen_name(ct, &el);
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        let name = unsafe { el.CurrentName() }
            .map(|b| String::from_utf16_lossy(&b))
            .unwrap_or_default();
        let kid = KnotenId::neu(haupt_anker, Vec::new(), &rolle, &name);
        Ok(baum_rekursiv(
            &walker,
            &el,
            &kid,
            g.tiefe,
            &mut budget,
            &walk_pids,
        ))
    }

    async fn a11y_knoten(&mut self, id: &str) -> Ergebnis<Knoten> {
        let (haupt_anker, pids) = self.sicherstellen_gebunden()?;
        let pids = pids.clone();
        let (uia, walker) = uia_starten()?;
        let (_, k) = element_aufloesen(&uia, &walker, id, haupt_anker, &pids)?;
        Ok(k)
    }

    async fn a11y_aktion(&mut self, id: &str, index: usize) -> Ergebnis<bool> {
        let (haupt_anker, pids) = self.sicherstellen_gebunden()?;
        let pids = pids.clone();
        let (uia, walker) = uia_starten()?;
        let (el, k) = element_aufloesen(&uia, &walker, id, haupt_anker, &pids)?;
        if ist_passwort(k.rolle_nr, &k.rolle, &k.name) {
            return Err(fehler("Passwortfeld: nie gelesen oder beschrieben"));
        }
        let Some(name) = k.aktionen.get(index).map(String::as_str) else {
            return Err(fehler("Aktionsindex ungueltig"));
        };
        let res = match name {
            "invoke" => pattern::<IUIAutomationInvokePattern>(&el, UIA_InvokePatternId)
                .ok_or_else(|| fehler("InvokePattern fehlt"))
                .and_then(|p| {
                    // SAFETY: COM UI Automation action on a live pattern pointer obtained from a non-password element.
                    unsafe { p.Invoke() }.map_err(|e| fehler(format!("Invoke: {e}")))
                }),
            "toggle" => pattern::<IUIAutomationTogglePattern>(&el, UIA_TogglePatternId)
                .ok_or_else(|| fehler("TogglePattern fehlt"))
                .and_then(|p| {
                    // SAFETY: COM UI Automation action on a live pattern pointer obtained from a non-password element.
                    unsafe { p.Toggle() }.map_err(|e| fehler(format!("Toggle: {e}")))
                }),
            "select" => {
                pattern::<IUIAutomationSelectionItemPattern>(&el, UIA_SelectionItemPatternId)
                    .ok_or_else(|| fehler("SelectionItemPattern fehlt"))
                    .and_then(|p| {
                        // SAFETY: COM UI Automation action on a live pattern pointer obtained from a non-password element.
                        unsafe { p.Select() }.map_err(|e| fehler(format!("Select: {e}")))
                    })
            }
            "expand" => {
                pattern::<IUIAutomationExpandCollapsePattern>(&el, UIA_ExpandCollapsePatternId)
                    .ok_or_else(|| fehler("ExpandCollapsePattern fehlt"))
                    .and_then(|p| {
                        // SAFETY: COM UI Automation action on a live pattern pointer obtained from a non-password element.
                        unsafe { p.Expand() }.map_err(|e| fehler(format!("Expand: {e}")))
                    })
            }
            "collapse" => {
                pattern::<IUIAutomationExpandCollapsePattern>(&el, UIA_ExpandCollapsePatternId)
                    .ok_or_else(|| fehler("ExpandCollapsePattern fehlt"))
                    .and_then(|p| {
                        // SAFETY: COM UI Automation action on a live pattern pointer obtained from a non-password element.
                        unsafe { p.Collapse() }.map_err(|e| fehler(format!("Collapse: {e}")))
                    })
            }
            _ => return Ok(false),
        };
        res.map(|()| true)
    }

    async fn a11y_text_setzen(&mut self, id: &str, text: &str) -> Ergebnis<bool> {
        let (haupt_anker, pids) = self.sicherstellen_gebunden()?;
        let pids = pids.clone();
        let (uia, walker) = uia_starten()?;
        let (el, k) = element_aufloesen(&uia, &walker, id, haupt_anker, &pids)?;
        if ist_passwort(k.rolle_nr, &k.rolle, &k.name) {
            return Err(fehler("Passwortfeld: nie gelesen oder beschrieben"));
        }
        let vp = pattern::<IUIAutomationValuePattern>(&el, UIA_ValuePatternId)
            .ok_or_else(|| fehler("Element unterstuetzt kein ValuePattern"))?;
        // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
        if schutz_aktiv(unsafe { vp.CurrentIsReadOnly() }) {
            return Err(fehler("Element ist schreibgeschuetzt"));
        }
        let bstr = BSTR::from(text);
        // SAFETY: COM UI Automation setter on a live non-read-only, non-password pattern pointer.
        unsafe { vp.SetValue(&bstr) }
            .map(|()| true)
            .map_err(|e| fehler(format!("ValuePattern::SetValue: {e}")))
    }

    async fn a11y_wert_setzen(&mut self, id: &str, wert: f64) -> Ergebnis<()> {
        let (haupt_anker, pids) = self.sicherstellen_gebunden()?;
        let pids = pids.clone();
        let (uia, walker) = uia_starten()?;
        let (el, k) = element_aufloesen(&uia, &walker, id, haupt_anker, &pids)?;
        if ist_passwort(k.rolle_nr, &k.rolle, &k.name) {
            return Err(fehler("Passwortfeld: nie gelesen oder beschrieben"));
        }
        if let Some(rv) = pattern::<IUIAutomationRangeValuePattern>(&el, UIA_RangeValuePatternId) {
            // SAFETY: COM UI Automation method on a live interface pointer; errors are handled fail-closed.
            if schutz_aktiv(unsafe { rv.CurrentIsReadOnly() }) {
                return Err(fehler("Element ist schreibgeschuetzt"));
            }
            // SAFETY: COM UI Automation setter on a live non-read-only, non-password pattern pointer.
            return unsafe { rv.SetValue(wert) }
                .map_err(|e| fehler(format!("RangeValuePattern::SetValue: {e}")));
        }
        Err(fehler("Element hat keinen setzbaren Zahlenwert"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uia_schutz_bleibt_bei_abfragefehler_aktiv() {
        let fehler = windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL);
        assert!(schutz_aktiv(Err(fehler)));
        assert!(schutz_aktiv(Ok(BOOL(1))));
        assert!(!schutz_aktiv(Ok(BOOL(0))));
    }
}
