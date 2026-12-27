#!/usr/bin/env fish
# Isolierte virtuelle KWin-Sitzung (eigener Bus, eigenes XDG_RUNTIME_DIR) fuer
# tests/virtuell.rs. Beruehrt NIE die echte Sitzung: env -i, kein DISPLAY, kein
# WAYLAND_DISPLAY des Desktops, kein /dev/uinput.
# Aufruf: fish tests/virtuell.fish <test-binary> <arbeitsordner unter /tmp>
set -l testbin $argv[1]
set -l wurzel $argv[2]
test -x "$testbin"; or begin; echo "Testbinary fehlt" >&2; exit 2; end
mkdir -p $wurzel/xdg; chmod 700 $wurzel/xdg
env -i HOME=$wurzel PATH=/usr/bin XDG_RUNTIME_DIR=$wurzel/xdg \
    WAYLAND_DISPLAY=kalnor-virt-0 XDG_CURRENT_DESKTOP=KDE XDG_SESSION_TYPE=wayland QT_QPA_PLATFORM=wayland \
    KALNOR_DESKTOP_VIRTUELL=1 TESTBIN=$testbin \
    dbus-run-session -- fish -c '
        kwin_wayland --virtual --socket kalnor-virt-0 --no-lockscreen --no-global-shortcuts \
            --width 1280 --height 800 >$XDG_RUNTIME_DIR/kwin.log 2>&1 &
        set kw $last_pid
        pipewire >$XDG_RUNTIME_DIR/pw.log 2>&1 &
        set pw $last_pid
        wireplumber >$XDG_RUNTIME_DIR/wp.log 2>&1 &
        set wp $last_pid
        for i in (seq 50); test -S $XDG_RUNTIME_DIR/kalnor-virt-0; and break; sleep 0.2; end
        sleep 1
        /usr/lib/at-spi-bus-launcher --launch-immediately >$XDG_RUNTIME_DIR/atspi.log 2>&1 &
        set ab $last_pid
        sleep 1
        /usr/lib/at-spi2-registryd >$XDG_RUNTIME_DIR/registry.log 2>&1 &
        set rg $last_pid
        sleep 1
        busctl --user set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true
        QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1 kcalc >$XDG_RUNTIME_DIR/kcalc.log 2>&1 &
        set kc $last_pid
        sleep 4
        $TESTBIN --ignored --nocapture --test-threads=1
        set rc $status
        kill $kc $rg $ab $wp $pw $kw 2>/dev/null
        exit $rc'
