#!/bin/sh
set -eu
umask 022
archive=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$archive/install-common.sh"
[ "$(id -u)" = 0 ] || cv_fail 'Run sudo ./install.sh after verifying the archive signature and checksum.'
for utility in /usr/bin/pkexec /usr/sbin/nft /usr/bin/systemctl /usr/bin/flock; do
    [ -x "$utility" ] || cv_fail "Install the documented runtime dependencies first: missing $utility."
done
[ -d "$archive/payload/usr" ] || cv_fail 'The binary payload is missing.'
[ -z "$(find "$archive/payload" -type l -print -quit)" ] || cv_fail 'The payload must not contain symbolic links.'
cv_prepare tar
find "$archive/payload" -type f | while IFS= read -r source; do
    destination=/${source#"$archive/payload/"}
    case "$destination" in
        /usr/bin/cvbbmso-client|/usr/libexec/cvbbmso-egress) mode=0755 ;;
        /usr/share/applications/edu.buaa.accoding.cvbbmso.desktop|/usr/share/icons/hicolor/128x128/apps/edu.buaa.accoding.cvbbmso.png|/usr/share/polkit-1/actions/edu.buaa.accoding.cvbbmso.egress.policy|/usr/lib/systemd/system/cvbbmso-egress-recover.service|/usr/lib/systemd/system/cvbbmso-egress-recover.timer|/usr/share/cvbbmso/install-origin|/usr/share/doc/cvbbmso/THIRD_PARTY_NOTICES.txt) mode=0644 ;;
        *) cv_fail "Unexpected payload file: $destination" ;;
    esac
    install -D -m "$mode" -o 0 -g 0 "$source" "$destination"
done
cv_finish
printf '%s\n' 'Installed CVBBMSO. Launch it from the application menu as your ordinary desktop user.'
