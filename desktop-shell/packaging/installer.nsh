; Custom NSIS install & uninstall hooks for Kalnor Desktop (Windows)
; Never touches external knowledge repositories (e.g. kalnor-wissen) or env_dir repos.

!macro customInstall
  StrCpy $R0 "unbekannt / unknown"
  IfFileExists "$APPDATA\kalnor\version.txt" 0 +6
    FileOpen $1 "$APPDATA\kalnor\version.txt" r
    FileRead $1 $R0
    FileClose $1
    ; Trim trailing CR/LF
    StrCpy $R1 $R0 1 -1
    StrCmp $R1 "$\n" 0 +2
      StrCpy $R0 $R0 -1

  ; Check if existing config or local data is present
  StrCpy $R2 "0"
  IfFileExists "$APPDATA\kalnor\*.*" 0 +2
    StrCpy $R2 "1"
  IfFileExists "$LOCALAPPDATA\kalnor\*.*" 0 +2
    StrCpy $R2 "1"

  StrCmp $R2 "1" 0 kalnor_inst_write_ver
    IfSilent kalnor_inst_write_ver 0
      MessageBox MB_YESNO|MB_ICONQUESTION \
        "Vorhandene Kalnor-Daten gefunden (Datenstand: $R0, Installer: ${VERSION}).$\r$\nMöchtest du die vorhandenen Daten übernehmen?$\r$\n(Ja = Übernehmen, Nein = Backup anlegen & frisch starten; Wissens-Repo bleibt unberührt.)$\r$\n$\r$\nExisting Kalnor data found (data: $R0, installer: ${VERSION}).$\r$\nKeep existing data? (Yes = Keep, No = Backup & start fresh; knowledge repo is untouched.)" \
        IDYES kalnor_inst_write_ver
        IfFileExists "$APPDATA\kalnor\*.*" 0 +2
          Rename "$APPDATA\kalnor" "$APPDATA\kalnor-backup-$R0"
        IfFileExists "$LOCALAPPDATA\kalnor\*.*" 0 +2
          Rename "$LOCALAPPDATA\kalnor" "$LOCALAPPDATA\kalnor-backup-$R0"

  kalnor_inst_write_ver:
  CreateDirectory "$APPDATA\kalnor"
  FileOpen $1 "$APPDATA\kalnor\version.txt" w
  FileWrite $1 "${VERSION}$\r$\n"
  FileClose $1
!macroend

!macro customUnInstall
  StrCpy $R0 ""
  IfFileExists "$APPDATA\kalnor\version.txt" 0 +5
    FileOpen $1 "$APPDATA\kalnor\version.txt" r
    FileRead $1 $R0
    FileClose $1
    StrCpy $R1 $R0 1 -1
    StrCmp $R1 "$\n" 0 +2
      StrCpy $R0 $R0 -1

  ; Always clean Electron app profile and desktop-updater cache
  RMDir /r "$APPDATA\Kalnor"
  RMDir /r "$LOCALAPPDATA\kalnor-desktop-updater"

  ; Ask before removing user configuration, secrets, and local app data
  IfSilent kalnor_uninst_skip_purge 0
    StrCmp $R0 "" kalnor_uninst_ask_plain 0
    StrCmp $R0 "${VERSION}" kalnor_uninst_ask_plain 0
      MessageBox MB_YESNO|MB_ICONEXCLAMATION \
        "ACHTUNG Versionsabweichung: Datenstand ($R0) != Uninstaller (${VERSION}).$\r$\nMöchtest du deine lokalen Kalnor-Konfigurationen, Schlüssel und Daten trotzdem entfernen?$\r$\n(Dein Wissens-Repo bleibt unangetastet.)$\r$\n$\r$\nWARNING version mismatch: data ($R0) != uninstaller (${VERSION}). Remove local config, secrets, and data anyway?" \
        IDNO kalnor_uninst_skip_purge
      Goto kalnor_uninst_do_purge

    kalnor_uninst_ask_plain:
    MessageBox MB_YESNO|MB_ICONQUESTION \
      "Möchtest du auch deine lokalen Kalnor-Konfigurationen, Schlüssel und Daten entfernen?$\r$\n$\r$\n(Dein Wissens-Repo und externe Git-Ordner bleiben unangetastet.)$\r$\n$\r$\nRemove local Kalnor configuration, secrets, and app data as well?$\r$\n(Your knowledge repo will NOT be touched.)" \
      IDNO kalnor_uninst_skip_purge

    kalnor_uninst_do_purge:
      RMDir /r "$APPDATA\kalnor"
      RMDir /r "$LOCALAPPDATA\kalnor"
      ReadEnvStr $0 "USERPROFILE"
      StrCmp $0 "" +2 0
        RMDir /r "$0\.config\kalnor"
  kalnor_uninst_skip_purge:
!macroend
