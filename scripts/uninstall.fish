#!/usr/bin/env fish
# Clean uninstallation of Kalnor (user services, caches, optional data/config + system package).
# External knowledge repositories remain untouched.

if type -q kalnor
    kalnor uninstall $argv
    or exit $status
else
    echo "Note: kalnor CLI not found in PATH; cleaning up user services directly."
    for unit in kalnor-web.service kalnor-tray.service kalnor-tray-login.service
        systemctl --user stop $unit 2>/dev/null; or true
        systemctl --user disable $unit 2>/dev/null; or true
    end
    rm -f ~/.config/systemd/user/kalnor-*.service
    systemctl --user daemon-reload 2>/dev/null; or true
    rm -rf ~/.cache/kalnor ~/.config/Kalnor
end

if test -f /etc/arch-release; and pacman -Q kalnor >/dev/null 2>&1
    echo "Removing system package kalnor via pacman..."
    sudo pacman -Rns kalnor
else if test -f /etc/debian_version; and dpkg -s kalnor >/dev/null 2>&1
    echo "Removing system package kalnor via apt..."
    sudo apt purge kalnor
end
