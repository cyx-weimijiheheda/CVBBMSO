# Shared installation transaction functions, embedded into native package hooks.

cv_fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

cv_check_abi() {
    cv_libc=$(getconf GNU_LIBC_VERSION) || cv_fail 'Unable to identify glibc. This package requires GNU/Linux with glibc 2.39 or newer.'
    cv_version=${cv_libc##* }
    case "$cv_version" in *.*) ;; *) cv_fail 'Unable to parse the glibc version.' ;; esac
    cv_major=${cv_version%%.*}
    cv_minor=${cv_version#*.}
    cv_minor=${cv_minor%%.*}
    case "$cv_major:$cv_minor" in *[!0-9:]*|:*|*:) cv_fail 'Unable to parse the glibc version.' ;; esac
    if [ "$cv_major" -lt 2 ] || { [ "$cv_major" -eq 2 ] && [ "$cv_minor" -lt 39 ]; }; then
        cv_fail "This package requires glibc 2.39 or newer; found $cv_version."
    fi
}

cv_prepare() {
    [ "$(id -u)" = 0 ] || cv_fail 'Run the installer as root.'
    cv_format=$1
    if [ -f /usr/share/cvbbmso/install-origin ]; then
        [ "$(cat /usr/share/cvbbmso/install-origin)" = "$cv_format" ] || cv_fail 'Uninstall the existing CVBBMSO package format before changing installation methods.'
    elif [ -e /usr/bin/cvbbmso-client ] || [ -e /usr/libexec/cvbbmso-egress ]; then
        cv_fail 'An unmanaged CVBBMSO installation exists; remove it explicitly first.'
    fi
    install -d -m 0755 -o 0 -g 0 /run/cvbbmso-egress /var/lib/cvbbmso
    [ ! -L /run/cvbbmso-egress/session.lock ] || cv_fail 'Unexpected session lock symlink.'
    exec 9>/run/cvbbmso-egress/session.lock
    flock -n 9 || cv_fail 'Close the active CVBBMSO examination session before installing or removing it.'
    # The persistent marker prevents a new helper from starting after this
    # package hook exits and before the package manager replaces both binaries.
    : >/var/lib/cvbbmso/maintenance
    chmod 0600 /var/lib/cvbbmso/maintenance
    flock -u 9
    exec 9>&-
    if [ -x /usr/libexec/cvbbmso-egress ]; then
        /usr/libexec/cvbbmso-egress recover
    fi
}

cv_finish() {
    /usr/libexec/cvbbmso-egress recover
    if [ -d /run/systemd/system ]; then
        systemctl daemon-reload
        systemctl enable --now cvbbmso-egress-recover.timer
    else
        systemctl enable cvbbmso-egress-recover.timer
    fi
    if command -v restorecon >/dev/null 2>&1; then
        restorecon /usr/bin/cvbbmso-client /usr/libexec/cvbbmso-egress
    fi
    rm -f /var/lib/cvbbmso/maintenance
}

cv_disable() {
    if [ -d /run/systemd/system ]; then
        systemctl disable --now cvbbmso-egress-recover.timer
    else
        systemctl disable cvbbmso-egress-recover.timer
    fi
}

cv_removed() {
    if [ -d /run/systemd/system ]; then systemctl daemon-reload; fi
    rm -f /var/lib/cvbbmso/maintenance
    rmdir /var/lib/cvbbmso 2>/dev/null || [ -d /var/lib/cvbbmso ]
}
