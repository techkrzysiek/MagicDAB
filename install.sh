#!/bin/sh
# MagicDAB for Linux, installed as a service that updates itself.
#
#   curl -fsSL https://raw.githubusercontent.com/techkrzysiek/MagicDAB/main/install.sh | sudo sh
#
# Run it again to repair or move to the latest version; the settings stay.
#   ... | sudo sh -s -- --uninstall   remove the program and the service, keep the data
#   ... | sudo sh -s -- --purge       remove everything, the settings and station list too
#   ... | sudo sh -s -- --yes         go on without waiting on an old system
#   ... | sudo sh -s -- --no-verify   install with an openssl too old to check the signature
#
# What it does: checks the system (64-bit, glibc 2.35 or newer, and whether it
# still gets security updates), installs libusb, unzip and openssl when missing,
# downloads the latest release (manifest signature and checksum checked), puts it
# in /opt/MagicDAB for the system user "magicdab", adds udev rules for the tuners
# and a systemd service. Updates: the program checks for a new version every 12
# hours and installs it by itself while no one listens (Settings > Internet >
# Updates turns that off); systemd starts the new version.
set -eu

REPO=techkrzysiek/MagicDAB
DIR=/opt/MagicDAB
SVC=magicdab
PORT=3222
# the key update manifests are signed with (SIGNING_KEYS in crates/server/src/update.rs)
PUBKEY='-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEA/q/7uZurL3MgvC1gLxn9YOLq6iRGBtO6QHv3IUy4asw=
-----END PUBLIC KEY-----'

say() { printf '%s\n' "$*"; }
step() { printf '\n==> %s\n' "$*"; }
warn() { printf 'WARNING: %s\n' "$*" >&2; }
die() { printf '\nERROR: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

ACTION=install
YES=0
VERIFY=1
WANT=
while [ $# -gt 0 ]; do
    case "$1" in
        --uninstall) ACTION=uninstall ;;
        --purge) ACTION=purge ;;
        --yes | -y) YES=1 ;;
        --no-verify) VERIFY=0 ;;
        --version) WANT=${2:-}; shift ;;
        -h | --help) sed -n '2,18p' "$0" 2>/dev/null || true; exit 0 ;;
        *) die "unknown option $1" ;;
    esac
    shift
done

# ---------------------------------------------------------------- the system

case "$(uname -s)" in
    Linux) ;;
    FreeBSD | OpenBSD | NetBSD) die "MagicDAB has no build for $(uname -s). It runs on Linux (or in a Linux virtual machine)." ;;
    Darwin) die "on a Mac use the macOS app: https://github.com/$REPO/releases/latest" ;;
    *) die "$(uname -s) is not supported: MagicDAB runs on Linux, Windows, macOS and Android." ;;
esac
[ "$(id -u)" = 0 ] || die "run it as root: ... | sudo sh   (or su -c 'sh install.sh')"

# the system's release, read in a subshell (os-release has VERSION, NAME and more)
osr() { (
    # shellcheck disable=SC1091
    [ -r /etc/os-release ] && . /etc/os-release
    eval "printf '%s' \"\${$1:-}\""
); }
ID=$(osr ID)
VERSION_ID=$(osr VERSION_ID)
PRETTY_NAME=$(osr PRETTY_NAME)
[ -n "$PRETTY_NAME" ] || PRETTY_NAME=Linux
# (the end of support some systems state themselves, YYYY-MM-DD)
SUPPORT_END=$(osr SUPPORT_END)

if [ "$ACTION" != install ]; then
    step "Removing MagicDAB"
    if [ -d /run/systemd/system ] && [ -f /etc/systemd/system/$SVC.service ]; then
        systemctl disable --now $SVC 2>/dev/null || true
        rm -f /etc/systemd/system/$SVC.service
        systemctl daemon-reload
    fi
    rm -f /etc/udev/rules.d/61-magicdab.rules
    have udevadm && udevadm control --reload-rules 2>/dev/null || true
    if have firewall-cmd && firewall-cmd --state >/dev/null 2>&1; then
        firewall-cmd --permanent --remove-port=$PORT/tcp >/dev/null 2>&1 && firewall-cmd --reload >/dev/null || true
    fi
    if [ "$ACTION" = purge ]; then
        rm -rf "$DIR"
        id $SVC >/dev/null 2>&1 && userdel $SVC 2>/dev/null || true
        say "MagicDAB, its settings and the user \"$SVC\" are removed."
    else
        find "$DIR" -mindepth 1 -maxdepth 1 ! -name data -exec rm -rf {} + 2>/dev/null || true
        say "MagicDAB is removed; its settings stay in $DIR/data (--purge removes them too)."
    fi
    exit 0
fi

step "Checking the system"
case "$(uname -m)" in
    x86_64 | amd64) ARCH=x64 ;;
    aarch64 | arm64) ARCH=arm64 ;;
    armv6* | armv7* | armhf | i?86)
        die "MagicDAB needs a 64-bit system ($(uname -m) is 32-bit). On a Raspberry Pi 3, 4 or 5 install the 64-bit Raspberry Pi OS." ;;
    *) die "no MagicDAB build for $(uname -m)" ;;
esac
# (a 64-bit kernel under a 32-bit system, e.g. an older Raspberry Pi OS)
[ "$(getconf LONG_BIT 2>/dev/null || echo 64)" = 64 ] || die "this system is 32-bit (on a 64-bit kernel): install the 64-bit version of it."

# Security updates of the system: end dates of the releases (LTS where there is one).
EOL=
YM=$(date +%Y%m)
major=${VERSION_ID%%.*}
minor=${VERSION_ID#*.}
[ "$minor" = "$VERSION_ID" ] && minor=0
num() { case "$1" in '' | *[!0-9]*) return 1 ;; esac; }
ended() { if [ "$YM" -gt "$1" ]; then EOL="$PRETTY_NAME stopped getting security updates in $(echo "$1" | sed 's/\(....\)\(..\)/\1-\2/')"; fi; }
case "$ID" in
    debian | raspbian)
        if num "$major"; then
            case "$major" in
                [0-9] | 10) ended 202406 ;;
                11) ended 202608 ;;
                12) ended 202806 ;;
                13) ended 203006 ;;
            esac
        fi ;;
    ubuntu | pop)
        if num "$major" && num "${minor#0}"; then
            if [ "$minor" = 04 ] && [ $((major % 2)) = 0 ]; then
                ended $((2000 + major + 5))04
            elif [ "$minor" = 04 ]; then
                ended $((2000 + major + 1))01
            else
                ended $((2000 + major + 1))07
            fi
        fi ;;
    linuxmint)
        if num "$major"; then
            case "$major" in
                1? | 20) ended 202504 ;;
                21) ended 202704 ;;
                22) ended 202904 ;;
            esac
        fi ;;
    fedora)
        # a release every April and October from 40 (2024-04); each ends a month after the second one after it
        if num "$major"; then
            if [ "$major" -lt 40 ]; then
                ended 202505
            else
                n=$((major + 2 - 40))
                if [ $((n % 2)) = 0 ]; then ended $((2024 + n / 2))05; else ended $((2024 + n / 2))11; fi
            fi
        fi ;;
    centos)
        if num "$major"; then
            case "$major" in
                [0-8]) ended 202406 ;;
                9) ended 202705 ;;
                10) ended 203001 ;;
            esac
        fi ;;
    rhel | almalinux | rocky | ol)
        if num "$major"; then
            case "$major" in
                [0-7]) ended 202406 ;;
                8) ended 202905 ;;
                9) ended 203205 ;;
            esac
        fi ;;
    opensuse-leap)
        if num "$major"; then
            case "$major" in
                1[0-5]) ended 202604 ;;
            esac
        fi ;;
esac
# where the table has no entry: the system's own end of support
if [ -z "$EOL" ] && [ -n "$SUPPORT_END" ]; then
    se=$(printf '%s' "$SUPPORT_END" | sed -n 's/^\([0-9]\{4\}\)-\([0-9]\{2\}\).*/\1\2/p')
    [ -n "$se" ] && ended "$se"
fi
# rolling releases: not updated for half a year
if [ -z "$EOL" ] && [ -f /var/log/pacman.log ]; then
    last=$(grep 'starting full system upgrade' /var/log/pacman.log | tail -n 1 | sed 's/^\[\([0-9-]*\).*/\1/')
    if [ -n "$last" ] && [ "$(date -d "$last" +%s 2>/dev/null || echo 0)" -lt $(($(date +%s) - 180 * 86400)) ]; then
        EOL="$PRETTY_NAME was last updated on $last (pacman -Syu updates it)"
    fi
fi

# glibc of the program's build
if ! GLIBC=$(getconf GNU_LIBC_VERSION 2>/dev/null); then
    die "this system has no glibc (Alpine and other musl systems): run MagicDAB in Docker instead, see https://github.com/$REPO#docker-on-linux"
fi
GLIBC=${GLIBC#glibc }
gmaj=${GLIBC%%.*}
gmin=${GLIBC#*.}
gmin=${gmin%%.*}
say "$PRETTY_NAME, $(uname -m), glibc $GLIBC"
if [ "$gmaj" -lt 2 ] || { [ "$gmaj" = 2 ] && [ "$gmin" -lt 35 ]; }; then
    [ -n "$EOL" ] && say "$EOL."
    die "MagicDAB needs glibc 2.35 or newer (Debian 12+, Ubuntu 22.04+, Fedora 36+, RHEL/Rocky/Alma 10+, Raspberry Pi OS bookworm+).
Move to a newer release of the system, or run MagicDAB in Docker: https://github.com/$REPO#docker-on-linux"
fi
if [ -n "$EOL" ]; then
    warn "$EOL."
    warn "MagicDAB will run, but a system without updates is open to attacks once it is reachable from the internet. Move to a supported release when you can."
    if [ "$YES" = 0 ]; then
        say "Going on in 15 s (Ctrl+C stops; --yes does not wait)..."
        sleep 15
    fi
fi

SYSTEMD=0
[ -d /run/systemd/system ] && SYSTEMD=1

if have docker && docker ps --format '{{.Names}}' 2>/dev/null | grep -qx magicdab; then
    die "a MagicDAB container (Docker) runs here: two copies would fight over the tuner and port $PORT. Stop it first (docker compose down in its folder)."
fi
if [ "$SYSTEMD" = 1 ] && ! systemctl is-active --quiet $SVC 2>/dev/null && have ss && ss -ltnH "sport = :$PORT" 2>/dev/null | grep -q .; then
    die "port $PORT is taken by another program (ss -ltnp shows which)."
fi

# ---------------------------------------------------------------- packages

PM=
for p in apt-get dnf yum zypper pacman xbps-install; do
    if have $p; then PM=$p; break; fi
done
pkg() {
    case "$PM" in
        apt-get) DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "$@" >/dev/null ;;
        dnf | yum) $PM install -y -q "$@" >/dev/null ;;
        zypper) zypper -n -q install "$@" >/dev/null ;;
        pacman) pacman -S --needed --noconfirm "$@" >/dev/null ;;
        xbps-install) xbps-install -y "$@" >/dev/null ;;
        *) return 1 ;;
    esac
}
UPDATED=0
need() { # need <what> <apt> <dnf> <zypper> <pacman> <xbps>
    what=$1; shift
    case "$PM" in
        apt-get) set -- "$1" ;; dnf | yum) set -- "$2" ;; zypper) set -- "$3" ;; pacman) set -- "$4" ;; xbps-install) set -- "$5" ;;
        *) die "$what is missing and no known package manager is here: install $what, then run this again" ;;
    esac
    say "Installing $what ($1)"
    if [ "$PM" = apt-get ] && [ "$UPDATED" = 0 ]; then apt-get update -qq >/dev/null 2>&1 || true; UPDATED=1; fi
    # (dnf: libusb1 on Fedora and RHEL 10, libusbx before)
    pkg "$@" || { [ "$1" = libusb1 ] && pkg libusbx; } || {
        [ "$PM" = pacman ] && die "pacman could not install $1: update the system first (pacman -Syu), then run this again"
        die "could not install $what ($1)"
    }
}
have curl || have wget || need curl curl curl curl curl curl
# (unzip, or what else opens a zip: bsdtar comes with pacman, python3 with most desktops)
have unzip || have bsdtar || have python3 || need unzip unzip unzip unzip unzip unzip
have useradd || need useradd passwd shadow-utils shadow shadow shadow
# (the manifest's signature is checked: no package without it)
have openssl || need openssl openssl openssl openssl openssl openssl
libusb() { ldconfig -p 2>/dev/null | grep -q 'libusb-1\.0\.so\.0' || ls /usr/lib*/libusb-1.0.so.0 /usr/lib/*-linux-gnu/libusb-1.0.so.0 /lib/*-linux-gnu/libusb-1.0.so.0 >/dev/null 2>&1; }
libusb || need libusb libusb-1.0-0 libusb1 libusb-1_0-0 libusb libusb
# a HackRF One plugged in: its library (MagicDAB loads it when the HackRF is chosen)
for d in /sys/bus/usb/devices/*; do
    [ "$(cat "$d/idVendor" 2>/dev/null)" = 1d50 ] && [ "$(cat "$d/idProduct" 2>/dev/null)" = 6089 ] || continue
    if ! ldconfig -p 2>/dev/null | grep -q 'libhackrf\.so'; then
        case "$PM" in apt-get) h=libhackrf0 ;; zypper) h=libhackrf0 ;; *) h=hackrf ;; esac
        say "Installing the HackRF library ($h)"
        pkg $h || warn "could not install $h: install the HackRF library yourself to use the HackRF"
    fi
    break
done

# ---------------------------------------------------------------- download

fetch() { # fetch <url> <file>
    if have curl; then curl -fsSL --retry 3 -o "$2" "$1"; else wget -q -O "$2" "$1"; fi
}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
if [ -n "$WANT" ]; then
    BASE=https://github.com/$REPO/releases/download/v${WANT#v}
else
    BASE=https://github.com/$REPO/releases/latest/download
fi
step "Downloading MagicDAB"
fetch "$BASE/latest.json" "$TMP/latest.json" || die "cannot download $BASE/latest.json (no internet, or no such version)"
# The manifest names the package and its checksum: without a good signature of
# the MagicDAB key nothing is installed, as the program's own updates do (one
# who could swap the files of a release could also leave the signature out).
fetch "$BASE/latest.json.sig" "$TMP/latest.json.sig" 2>/dev/null ||
    die "the update manifest has no signature ($BASE/latest.json.sig): nothing installed"
printf '%s\n' "$PUBKEY" > "$TMP/key.pem"
if openssl pkeyutl -verify -pubin -inkey "$TMP/key.pem" -rawin -in "$TMP/latest.json" -sigfile "$TMP/latest.json.sig" >/dev/null 2>&1; then
    say "Manifest signature: good"
elif openssl pkeyutl -help 2>&1 | grep -q -- -rawin; then
    die "the update manifest is not signed with the MagicDAB key: nothing installed"
elif [ "$VERIFY" = 0 ]; then
    warn "openssl $(openssl version 2>/dev/null | cut -d' ' -f2) cannot check the signature (3.0 needed): installing on the checksum alone (--no-verify)"
else
    die "openssl $(openssl version 2>/dev/null | cut -d' ' -f2) is too old to check the signature (3.0 needed): update it, or run with --no-verify"
fi
flat=$(tr -d '\n\r' < "$TMP/latest.json")
NEW=$(printf '%s' "$flat" | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
entry=$(printf '%s' "$flat" | sed -n "s/.*\"linux-$ARCH\"[[:space:]]*:[[:space:]]*{\([^}]*\)}.*/\1/p")
URL=$(printf '%s' "$entry" | sed -n 's/.*"url"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
SHA=$(printf '%s' "$entry" | sed -n 's/.*"sha256"[[:space:]]*:[[:space:]]*"\([0-9a-f]*\)".*/\1/p')
[ -n "$URL" ] && [ -n "$SHA" ] || die "version $NEW has no package for linux-$ARCH"
case "$URL" in https://github.com/$REPO/*) ;; *) die "unexpected package address $URL" ;; esac
say "MagicDAB $NEW for linux-$ARCH"
fetch "$URL" "$TMP/magicdab.zip" || die "cannot download $URL"
[ "$(sha256sum "$TMP/magicdab.zip" | cut -d' ' -f1)" = "$SHA" ] || die "the package's checksum does not match: nothing installed"
mkdir -p "$TMP/x"
if have unzip; then unzip -q "$TMP/magicdab.zip" -d "$TMP/x"
elif have bsdtar; then bsdtar -xf "$TMP/magicdab.zip" -C "$TMP/x"
else python3 -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$TMP/magicdab.zip" "$TMP/x"
fi
[ -f "$TMP/x/MagicDAB/magicdab" ] || die "the package has no program"

# ---------------------------------------------------------------- install

step "Installing in $DIR"
if ! id $SVC >/dev/null 2>&1; then
    nologin=$(command -v nologin || echo /bin/false)
    useradd --system --user-group --home-dir "$DIR" --no-create-home --shell "$nologin" $SVC
fi
# the FM tuner's serial port and the tuners of other rules
for g in plugdev dialout uucp; do
    getent group $g >/dev/null 2>&1 && usermod -a -G $g $SVC
done
# The service's user owns the folder (the program replaces its own files when it
# updates): what it may have put there is not followed. Links are refused, the
# program's files are removed and moved in anew rather than written through,
# and ownership changes the links themselves (a link to /etc/shadow stays one).
for p in "$DIR" "$DIR/data" "$DIR/data/settings.json"; do
    [ -L "$p" ] && die "$p is a symbolic link: not touched, look at it first"
done
FRESH=1
[ -e "$DIR/data/settings.json" ] && FRESH=0
[ "$SYSTEMD" = 1 ] && systemctl stop $SVC 2>/dev/null || true
mkdir -p "$DIR/data"
for f in "$TMP/x/MagicDAB/"* "$TMP/x/MagicDAB/".[!.]*; do
    [ -e "$f" ] || [ -L "$f" ] || continue
    name=${f##*/}
    # (the settings and the station list are in data: never the package's)
    [ "$name" = data ] && continue
    rm -rf "${DIR:?}/$name"
    # (-T: a link to a folder put there meanwhile is replaced or refused, never entered)
    mv -T "$f" "$DIR/$name"
done
if [ "$FRESH" = 1 ]; then
    # a new installation: the setup wizard at the first visit, and updates by
    # themselves (the program's own default is off)
    # (listenPort: a settings file without it is taken for one from before 0.3.23, port 8080)
    printf '%s\n' '{"setupPending": true, "updateAuto": true, "listenPort": '$PORT', "access": {"trustLocalProxies": false}}' > "$DIR/data/settings.json"
    chmod 600 "$DIR/data/settings.json"
fi
# (the program replaces its own files when it updates)
chown -R -h $SVC:$SVC "$DIR"
chmod 755 "$DIR" "$DIR/magicdab"

# tuners for the service's user: RTL-SDR (every RTL2832U stick librtlsdr
# knows), HackRF One, DTR-100
# (no udev: a container)
[ -d /etc/udev ] && mkdir -p /etc/udev/rules.d && cat > /etc/udev/rules.d/61-magicdab.rules <<EOF
# MagicDAB (install.sh): the tuners for the user "$SVC"; uaccess keeps them for the desktop user
SUBSYSTEM=="usb", ATTRS{idVendor}=="0bda", ATTRS{idProduct}=="2832", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0bda", ATTRS{idProduct}=="2838", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0413", ATTRS{idProduct}=="6680", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0413", ATTRS{idProduct}=="6f0f", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0458", ATTRS{idProduct}=="707f", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00a9", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00b3", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00b4", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00b5", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00b7", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00b8", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00b9", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00c0", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00c6", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00d3", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00d7", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0ccd", ATTRS{idProduct}=="00e0", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1554", ATTRS{idProduct}=="5020", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="15f4", ATTRS{idProduct}=="0131", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="15f4", ATTRS{idProduct}=="0133", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="185b", ATTRS{idProduct}=="0620", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="185b", ATTRS{idProduct}=="0650", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="185b", ATTRS{idProduct}=="0680", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d393", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d394", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d395", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d397", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d398", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d39d", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d3a4", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d3a8", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d3af", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1b80", ATTRS{idProduct}=="d3b0", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1d19", ATTRS{idProduct}=="1101", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1d19", ATTRS{idProduct}=="1102", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1d19", ATTRS{idProduct}=="1103", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1d19", ATTRS{idProduct}=="1104", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1f4d", ATTRS{idProduct}=="a803", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1f4d", ATTRS{idProduct}=="b803", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1f4d", ATTRS{idProduct}=="c803", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1f4d", ATTRS{idProduct}=="d286", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1f4d", ATTRS{idProduct}=="d803", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1d50", ATTRS{idProduct}=="6089", MODE="0660", GROUP="$SVC", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="16c0", ATTRS{idProduct}=="05dc", MODE="0660", GROUP="$SVC", TAG+="uaccess"
EOF
if have udevadm; then
    udevadm control --reload-rules 2>/dev/null || true
    udevadm trigger --subsystem-match=usb --action=add 2>/dev/null || true
fi

if [ "$SYSTEMD" = 0 ]; then
    say ""
    say "MagicDAB $NEW is in $DIR, but this system has no systemd to run it as a service."
    say "Start it (it updates and restarts itself):"
    say "  su -s /bin/sh $SVC -c '$DIR/magicdab --no-browser'"
    say "and add that to the start of the system (init script, runit service...)."
    exit 0
fi

cat > /etc/systemd/system/$SVC.service <<EOF
# MagicDAB (install.sh). The program updates itself in $DIR and exits;
# Restart= starts the new version.
[Unit]
Description=MagicDAB DAB+ receiver
Wants=network-online.target
After=network-online.target

[Service]
User=$SVC
Group=$SVC
WorkingDirectory=$DIR
ExecStart=$DIR/magicdab --no-browser
Restart=always
RestartSec=2
NoNewPrivileges=yes
ProtectSystem=full
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable --now $SVC >/dev/null 2>&1 || systemctl enable --now $SVC

# other devices of the network reach the page
if have firewall-cmd && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd --permanent --add-port=$PORT/tcp >/dev/null && firewall-cmd --reload >/dev/null && say "firewalld: port $PORT/tcp opened"
elif have ufw && ufw status 2>/dev/null | grep -q '^Status: active'; then
    ufw allow $PORT/tcp >/dev/null && say "ufw: port $PORT/tcp opened"
fi

step "Starting"
up=0
for _ in $(seq 1 30); do
    if have curl; then curl -fsS -o /dev/null "http://127.0.0.1:$PORT/" 2>/dev/null && { up=1; break; }
    else wget -q -O /dev/null "http://127.0.0.1:$PORT/" 2>/dev/null && { up=1; break; }; fi
    sleep 1
done
IP=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p')
if [ "$up" = 1 ]; then
    say "MagicDAB $NEW runs: http://${IP:-<this computer>}:$PORT/"
else
    warn "MagicDAB does not answer yet: journalctl -u $SVC -e shows why."
fi
if [ "$FRESH" = 1 ]; then
    # (the program makes up an admin password at its first start and writes it
    # only to its log: the wizard opens after that login, so it is shown here)
    PW=$(sed -n 's/.*Generated admin password: \([a-z]*\).*/\1/p' "$DIR/data/magicdab.log" 2>/dev/null | tail -n 1)
    [ -z "$PW" ] && have journalctl && PW=$(journalctl -u "$SVC" --no-pager -o cat 2>/dev/null | sed -n 's/.*Generated admin password: \([a-z]*\).*/\1/p' | tail -n 1)
    if [ -n "$PW" ]; then
        say "First visit: log in as administrator with the password $PW"
        say "  (the setup wizard then asks for the tuner, the place and a password of your own)."
    else
        say "First visit: log in as administrator with the password from the log:"
        say "  sudo grep -i 'admin password' $DIR/data/magicdab.log"
    fi
fi
say "Updates: by themselves while no one listens (Settings > Internet > Updates)."
say "Log: journalctl -u $SVC -f   Stop: systemctl stop $SVC   Remove: ... | sudo sh -s -- --uninstall"
