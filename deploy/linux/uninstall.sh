#!/bin/sh
set -eu
archive=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$archive/install-common.sh"
cv_prepare tar
cv_disable
rm -f /usr/bin/cvbbmso-client /usr/libexec/cvbbmso-egress \
    /usr/share/applications/edu.buaa.accoding.cvbbmso.desktop \
    /usr/share/icons/hicolor/128x128/apps/edu.buaa.accoding.cvbbmso.png \
    /usr/share/polkit-1/actions/edu.buaa.accoding.cvbbmso.egress.policy \
    /usr/lib/systemd/system/cvbbmso-egress-recover.service \
    /usr/lib/systemd/system/cvbbmso-egress-recover.timer \
    /usr/share/cvbbmso/install-origin \
    /usr/share/doc/cvbbmso/THIRD_PARTY_NOTICES.txt
cv_removed
printf '%s\n' 'Uninstalled CVBBMSO. Per-user recordings and examination journals were preserved.'
