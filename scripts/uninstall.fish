#!/usr/bin/env fish
# Saubere Deinstallation von Kalnor (Dienste, Caches, optional Daten/Konfig + Systempaket).
# Das Wissens-Repo (z. B. kalnor-wissen) bleibt in jedem Fall unberührt.

if type -q kalnor
    kalnor uninstall $argv
    or exit $status
else
    echo "Hinweis: kalnor CLI nicht im PATH; bereinige User-Dienste direkt."
    for unit in kalnor-web.service kalnor-tray.service kalnor-tray-login.service
        systemctl --user stop $unit 2>/dev/null; or true
        systemctl --user disable $unit 2>/dev/null; or true
    end
    rm -f ~/.config/systemd/user/kalnor-*.service
    systemctl --user daemon-reload 2>/dev/null; or true
    rm -rf ~/.cache/kalnor ~/.config/Kalnor
end

if test -f /etc/arch-release; and pacman -Q kalnor >/dev/null 2>&1
    echo "Entferne Systempaket kalnor via pacman..."
    sudo pacman -Rns kalnor
else if test -f /etc/debian_version; and dpkg -s kalnor >/dev/null 2>&1
    echo "Entferne Systempaket kalnor via apt..."
    sudo apt purge kalnor
end
