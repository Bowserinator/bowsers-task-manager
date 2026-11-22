#!/bin/sh
# Post-install / post-remove hook: refresh the icon, desktop-entry and font caches so shells and
# window managers see btm's icon and the app finds its fonts right away. Missing tools are skipped; this never fails.
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
fi
if command -v fc-cache >/dev/null 2>&1; then
    fc-cache -f /usr/share/fonts/bowsers-task-manager >/dev/null 2>&1 || true
fi
exit 0
