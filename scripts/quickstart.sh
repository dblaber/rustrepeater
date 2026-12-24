#!/usr/bin/env bash
# rustrepeater quickstart — one command from a clone (or a bare machine) to a
# running, password-protected dashboard in monitor (RX-only) mode.
#
#   ./scripts/quickstart.sh                      # detect everything; a TUI on a terminal
#   ./scripts/quickstart.sh --tui                # the setup menu, arrow keys
#   ./scripts/quickstart.sh --method docker --radio usb
#   ./scripts/quickstart.sh --method native --radio spi --spi-slot 1
#   ./scripts/quickstart.sh --method docker --radio sim   # no hardware: simulated air
#   ./scripts/quickstart.sh --dry-run             # print the plan, write nothing
#
# What it does, in order:
#   1. finds (or clones) the checkout, detects the radio,
#   2. seeds config/config.toml from the tested seed and adapts it to the
#      method/radio (USB auto-detect, SPI pin map, native state paths),
#   3. generates an admin password (reused from .env / the config if one
#      already exists — never rotated silently),
#   4. starts the daemon in monitor mode and waits until the dashboard answers,
#   5. prints the URL, the user and the password.
#
# It never enables relaying, never adds a channel key, and never writes a
# secret into a tracked file: .env and config/ are gitignored. The daemon
# starts RX-only; flip the mode in the dashboard when the slot plan is right.
#
# Run it again after a USB replug: it re-resolves the device node (USB bus
# numbers move on every replug) and recreates the container. For a native
# run it is idempotent — an existing config and password are kept.
#
# Legal note: this drives a radio transmitter. The seed plan is the US band
# plan; check your regulator's rules before relaying. See docs/legal.md.

set -euo pipefail

GITLAB_URL="https://gitlab.com/corruptedstack/rustrepeater.git"
GITHUB_URL="https://github.com/dblaber/rustrepeater.git"

METHOD=""        # docker | native
RADIO=""         # usb | spi | sim
SPI_DEVICE=""    # /dev/spidevX.Y override
SPI_CHIP=""      # /dev/gpiochipN override
SPI_SLOT=1       # RAK6421 slot 1 (verified) or 2 (as reported, unverified)
BIND="127.0.0.1"
PORT=8081        # docker host port; native: the [web] listen port
PASSWORD=""      # --password; otherwise generated (or reused)
INSTALL_DIR=""   # default: this checkout, or ./rustrepeater when cloning
NO_START=0
FORCE=0
DRY_RUN=0
TUI=0

usage() {
    # $0 is a real file when run from a checkout; when piped (`curl … | bash`)
    # it is not, and the header cannot be re-read — the options below still can.
    [ -f "$0" ] && sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'
    cat <<'EOF'

Options:
  --method docker|native   Docker (recommended on SBCs) or a native build.
                           Default: docker when Docker + Compose are present.
  --radio usb|spi|sim      CH341 USB radio, SPI hat, or simulated air (no RF).
                           Default: a detected 1a86:5512 adapter, else an
                           existing /dev/spidev*, else sim.
  --spi-slot 1|2           RAK6421 slot for --radio spi (default 1).
  --spi-device PATH        /dev/spidevX.Y override (default: first found).
  --spi-chip PATH          /dev/gpiochipN override (default: first found).
  --bind ADDR              Dashboard host address (default 127.0.0.1).
                           Use 0.0.0.0 for LAN access — cleartext, password only.
  --port N                 Host port (docker) / listen port (native). Default 8081.
  --password PW            Admin password. Default: generated and printed once.
  --install-dir DIR        Where to work (default: this checkout, else ./rustrepeater).
  --tui                    Interactive setup menu (arrow keys). This is what a
                           bare run does on a terminal; scripts should use flags.
  --no-start               Write config/.env only; do not start the daemon.
  --force                  Overwrite an existing config (a .bak is kept first).
  --dry-run                Print the detected plan and exit, writing nothing.
  -h, --help               This help.
EOF
}

die() { printf 'quickstart: %s\n' "$*" >&2; exit 1; }
warn() { printf 'quickstart: warning: %s\n' "$*" >&2; }
have() { command -v "$1" >/dev/null 2>&1; }

while [ $# -gt 0 ]; do
    case "$1" in
        --method)    METHOD=${2:-}; METHOD_EXPLICIT=1; shift 2 ;;
        --radio)     RADIO=${2:-}; RADIO_EXPLICIT=1; shift 2 ;;
        --spi-slot)  SPI_SLOT=${2:-}; shift 2 ;;
        --spi-device) SPI_DEVICE=${2:-}; shift 2 ;;
        --spi-chip)  SPI_CHIP=${2:-}; shift 2 ;;
        --bind)      BIND=${2:-}; shift 2 ;;
        --port)      PORT=${2:-}; shift 2 ;;
        --password)  PASSWORD=${2:-}; shift 2 ;;
        --install-dir) INSTALL_DIR=${2:-}; shift 2 ;;
        --tui)       TUI=1; shift ;;
        --no-start)  NO_START=1; shift ;;
        --force)     FORCE=1; shift ;;
        --dry-run)   DRY_RUN=1; shift ;;
        -h|--help)   usage; exit 0 ;;
        *) die "unknown option: $1 (try --help)" ;;
    esac
done

case "$METHOD" in ""|docker|native) ;; *) die "--method must be docker or native" ;; esac
case "$RADIO" in ""|usb|spi|sim) ;; *) die "--radio must be usb, spi or sim" ;; esac
case "$SPI_SLOT" in 1|2) ;; *) die "--spi-slot must be 1 or 2" ;; esac
case "$PORT" in (*[!0-9]*|"") die "--port must be a number" ;; esac
[ "$(uname -s 2>/dev/null)" = "Linux" ] || die "rustrepeater targets Linux; this is $(uname -s 2>/dev/null || echo unknown)"

# ---------------------------------------------------------------- detection --

usb_adapter_count() {
    local n=0 dir
    for dir in /sys/bus/usb/devices/*/; do
        [ -f "${dir}idVendor" ] && [ -f "${dir}dev" ] || continue
        [ "$(cat "${dir}idVendor" 2>/dev/null)" = "1a86" ] &&
        [ "$(cat "${dir}idProduct" 2>/dev/null)" = "5512" ] && n=$((n + 1))
    done
    printf '%s\n' "$n"
}

first_spidev() { ls /dev/spidev* 2>/dev/null | sort | head -n 1 || true; }
first_gpiochip() { ls /dev/gpiochip* 2>/dev/null | sort | head -n 1 || true; }

detect_radio() {
    [ -n "$RADIO" ] && return 0
    if [ "$(usb_adapter_count)" -ge 1 ]; then RADIO=usb
    elif [ -n "$(first_spidev)" ]; then RADIO=spi
    else RADIO=sim; fi
}

detect_method() {
    [ -n "$METHOD" ] && return 0
    if have docker && docker compose version >/dev/null 2>&1; then METHOD=docker
    else METHOD=native; fi
}

ask() { # ask <prompt> <default> — interactive only; non-tty keeps the default
    local prompt=$1 default=$2 answer=""
    if [ -t 0 ]; then
        printf '%s [%s] ' "$prompt" "$default" >&2
        IFS= read -r answer || answer=""
    fi
    printf '%s\n' "${answer:-$default}"
}

# ---------------------------------------------------------------------- TUI --
# Arrow-key menus, pure bash + ANSI escapes — no dialog/whiptail dependency.
# Runs only on a tty: a bare `quickstart.sh` on a terminal, or `--tui`.
# It fills the same globals the flags do, then the normal flow takes over.

# TUI results are globals, never $(...) captures: a subshell cannot hand a
# keystroke typed ahead back to its parent, and the menus read single bytes
# while the text prompts read lines — the byte the menu's Enter swallows
# (the LF half of a CR+LF Enter) and the byte a fast typist races ahead with
# both have to survive in the same shell.
TUI_SEL=""      # index chosen by tui_menu
TUI_ANS=""      # value read by tui_text / tui_yesno
TUI_PENDING=""  # one byte read ahead by a menu, to be the next line's first char

tui_menu() { # tui_menu <title> <initial-index> <option>... -> sets TUI_SEL
    local title=$1 sel=$2 key seq i
    shift 2
    local opts=("$@") n=${#opts[@]}
    while :; do
        printf '\033[H\033[2J\033[1m%s\033[0m\n\n' "$title" >&2
        for i in "${!opts[@]}"; do
            if [ "$i" = "$sel" ]; then printf '  \033[36m▶ %s\033[0m\n' "${opts[$i]}" >&2
            else printf '    %s\n' "${opts[$i]}" >&2; fi
        done
        printf '\n  ↑/↓ or j/k · Enter to choose · q to quit\n' >&2
        IFS= read -rsn1 key || return 1
        case "$key" in
            $'\x1b')
                # Arrow keys arrive as ESC [ A/B, or ESC O A/B in
                # application cursor mode — accept both shapes.
                IFS= read -rsn1 seq || seq=""
                case "$seq" in
                    '['|'O') IFS= read -rsn1 seq || seq="" ;;
                esac
                case "$seq" in A) sel=$(( (sel + n - 1) % n )) ;; B) sel=$(( (sel + 1) % n )) ;; esac ;;
            j) sel=$(( (sel + 1) % n )) ;;
            k) sel=$(( (sel + n - 1) % n )) ;;
            q) return 1 ;;
            ''|$'\r')
                # Enter. One look at what follows: the LF half of a
                # CR+LF Enter is discarded here, before the next screen
                # exists; a real byte typed ahead is stashed for it.
                if IFS= read -rsn1 -t 0.05 seq; then
                    case "$seq" in $'\r'|'') : ;; *) TUI_PENDING=$seq ;; esac
                fi
                TUI_SEL=$sel; return 0 ;;
        esac
    done
}

tui_line() { # read one line byte by byte; sets TUI_ANS
    # Byte-by-byte on purpose: mixing the menu's single-byte raw reads with
    # a line read lets a CR+LF Enter's second half leak into the next
    # prompt as an empty answer, skipping it entirely (the menu swallows
    # it on Enter; this read never has to guess). A byte a menu read
    # ahead is the line's first character.
    local ch line="${TUI_PENDING:-}"
    TUI_PENDING=""
    while IFS= read -n1 ch; do
        case "$ch" in
            $'\r'|'') TUI_ANS=$line; return 0 ;;  # Enter (LF arrives as empty)
            $'\x7f'|$'\x08') line=${line%?} ;;
            *) line+="$ch" ;;
        esac
    done
    TUI_ANS=$line
}

tui_hidden() { # like tui_line, but with echo off (passwords)
    local ch line="${TUI_PENDING:-}"
    TUI_PENDING=""
    while IFS= read -rsn1 ch; do
        case "$ch" in
            $'\r'|'') TUI_ANS=$line; return 0 ;;
            $'\x7f'|$'\x08') line=${line%?} ;;
            *) line+="$ch" ;;
        esac
    done
    TUI_ANS=$line
}

tui_text() { # tui_text <prompt> <default> -> sets TUI_ANS
    printf '\033[H\033[2J\n  %s [%s] ' "$1" "$2" >&2
    tui_line
    TUI_ANS=${TUI_ANS:-$2}
}

tui_yesno() { # tui_yesno <question> <default y|n> -> 0 for yes, 1 for no
    printf '\033[H\033[2J\n  %s  [%s] ' "$1" "$([ "$2" = y ] && echo 'Y/n' || echo 'y/N')"
    tui_line
    local ans=$TUI_ANS
    case "${ans,,}" in
        y|yes) return 0 ;;
        n|no) return 1 ;;
        '') [ "$2" = y ] ;;
        *) return 1 ;;
    esac
}

tui_run() {
    trap 'printf "\033[?25h"' EXIT
    printf '\033[?25l'
    local idx usb_n spidev gpiochip
    usb_n=$(usb_adapter_count)
    spidev=$(first_spidev); gpiochip=$(first_gpiochip)

    tui_menu "rustrepeater — how should it run?" \
        "$([ "$METHOD" = docker ] && echo 0 || echo 1)" \
        "Docker — container, recommended on SBCs" \
        "Native — build from source on this machine" || die "setup cancelled"
    idx=$TUI_SEL
    [ "$idx" = 0 ] && METHOD=docker || METHOD=native

    tui_menu "Which radio?" \
        "$(case "$RADIO" in usb) echo 0 ;; spi) echo 1 ;; *) echo 2 ;; esac)" \
        "USB radio (CH341 / MeshToad)${usb_n:+ — $usb_n adapter(s) found}" \
        "SPI hat${spidev:+ — $spidev found}" \
        "Simulated air — no hardware, no RF" || die "setup cancelled"
    idx=$TUI_SEL
    case "$idx" in 0) RADIO=usb ;; 1) RADIO=spi ;; *) RADIO=sim ;; esac

    if [ "$RADIO" = spi ]; then
        tui_menu "SPI hat — which slot?" "$([ "$SPI_SLOT" = 1 ] && echo 0 || echo 1)" \
            "Slot 1 — verified (RAK6421 + RAK13302)" \
            "Slot 2 — as reported, unverified" || die "setup cancelled"
        idx=$TUI_SEL
        [ "$idx" = 0 ] && SPI_SLOT=1 || SPI_SLOT=2
        tui_text "SPI device" "${SPI_DEVICE:-$spidev}"; SPI_DEVICE=$TUI_ANS
        tui_text "GPIO chip" "${SPI_CHIP:-$gpiochip}"; SPI_CHIP=$TUI_ANS
    fi

    tui_menu "Where can the dashboard be reached from?" \
        "$([ "$BIND" = 0.0.0.0 ] && echo 1 || echo 0)" \
        "This machine only (127.0.0.1)" \
        "My LAN (0.0.0.0) — cleartext HTTP, password only" || die "setup cancelled"
    idx=$TUI_SEL
    if [ "$idx" = 1 ]; then
        if tui_yesno "The dashboard will be reachable on the LAN over cleartext HTTP. The password authenticates but does not encrypt. Continue?" n; then
            BIND=0.0.0.0
        else
            BIND=127.0.0.1
        fi
    else
        BIND=127.0.0.1
    fi
    tui_text "Dashboard port" "$PORT"; PORT=$TUI_ANS
    case "$PORT" in (*[!0-9]*|"") PORT=8081 ;; esac

    tui_menu "Admin password" 0 \
        "Generate one for me (printed once)" \
        "I'll type my own" || die "setup cancelled"
    idx=$TUI_SEL
    if [ "$idx" = 1 ]; then
        local pw1 pw2 tries=0
        while [ $tries -lt 2 ]; do
            printf '\033[H\033[2J\n  Password (hidden): '
            tui_hidden; pw1=$TUI_ANS; printf '\n'
            printf '  Again, to confirm: '
            tui_hidden; pw2=$TUI_ANS; printf '\n'
            if [ -n "$pw1" ] && [ "$pw1" = "$pw2" ]; then PASSWORD=$pw1; break; fi
            tries=$((tries + 1))
            [ $tries -lt 2 ] && printf '\033[H\033[2J\n  The two entries did not match — try again.\n' && sleep 1
        done
        [ -n "$PASSWORD" ] || printf '  Falling back to a generated password.\n' >&2
    fi

    printf '\033[H\033[2J\033[1mReview\033[0m\n\n  method:    %s\n  radio:     %s%s\n  dashboard: http://%s:%s/  (user: admin)\n  mode:      monitor (RX-only)\n\n' \
        "$METHOD" "$RADIO" \
        "$([ "$RADIO" = spi ] && printf ' (slot %s, %s on %s)' "$SPI_SLOT" "$SPI_DEVICE" "$SPI_CHIP")" \
        "$BIND" "$PORT"
    if tui_yesno "Start rustrepeater now?" y; then NO_START=0; else NO_START=1; fi
    trap - EXIT
    printf '\033[?25h'
    printf 'quickstart: TUI choices: method=%s radio=%s bind=%s:%s%s\n' \
        "$METHOD" "$RADIO" "$BIND" "$PORT" "$([ "$NO_START" = 1 ] && echo ' (config only)')" >&2
}

detect_radio; detect_method
if [ "$TUI" = 1 ] || { [ -t 0 ] && [ "${METHOD_EXPLICIT:-0}" = 0 ] && [ "${RADIO_EXPLICIT:-0}" = 0 ]; }; then
    [ -t 0 ] || die "--tui needs a terminal (stdin is not a tty) — use flags or --dry-run instead"
    tui_run
elif [ -t 0 ] && [ "${RADIO_EXPLICIT:-0}" = 0 ]; then
    # Confirm the detected guess only when a human is at the keyboard;
    # scripts and agents get the detection silently.
    RADIO=$(ask "Radio (usb/spi/sim)" "$RADIO")
    case "$RADIO" in usb|spi|sim) ;; *) die "radio must be usb, spi or sim" ;; esac
fi

if [ "$RADIO" = spi ] && [ -z "$SPI_DEVICE" ]; then SPI_DEVICE=$(first_spidev); fi
if [ "$RADIO" = spi ] && [ -z "$SPI_CHIP" ]; then SPI_CHIP=$(first_gpiochip); fi
if [ "$RADIO" = spi ] && { [ -z "$SPI_DEVICE" ] || [ -z "$SPI_CHIP" ]; }; then
    die "no SPI device found: plug in the hat (or pass --spi-device/--spi-chip). ls /dev/spidev* /dev/gpiochip*"
fi
[ "$METHOD" = docker ] && [ "$RADIO" = spi ] && [ "$SPI_SLOT" = 2 ] &&
    warn "RAK6421 slot 2 is as-reported, not verified — confirm its pins with gpioinfo first"
[ "$RADIO" = spi ] && warn "SPI TX through a switched front end (e.g. RAK13302) is uncalibrated — monitor first, check conducted power before relaying"

if [ "$DRY_RUN" = 1 ]; then
    cat <<EOF
quickstart plan (dry run — nothing written):
  method:    $METHOD
  radio:     $RADIO$( [ "$RADIO" = spi ] && printf ' (slot %s, %s on %s)' "$SPI_SLOT" "$SPI_DEVICE" "$SPI_CHIP" )
  dashboard: http://$BIND:$PORT/   (user: admin, password: $( [ -n "$PASSWORD" ] && echo "set" || echo "generated unless --password" ))
  install:   ${INSTALL_DIR:-<this checkout, or ./rustrepeater>}
  start:     $( [ "$NO_START" = 1 ] && echo "no (--no-start)" || echo "yes, monitor (RX-only)" )
EOF
    exit 0
fi

# --------------------------------------------------------------- the checkout --

script_dir=$(cd "$(dirname "$0")" && pwd)
is_checkout() { [ -f "$1/docker-compose.yml" ] && [ -f "$1/container/config.example.toml" ]; }

if [ -z "$INSTALL_DIR" ]; then
    if is_checkout "$script_dir/.."; then INSTALL_DIR=$(cd "$script_dir/.." && pwd)
    elif is_checkout "."; then INSTALL_DIR=$(pwd)
    else INSTALL_DIR="$PWD/rustrepeater"; fi
fi

if ! is_checkout "$INSTALL_DIR"; then
    have git || die "no checkout at $INSTALL_DIR and git is not installed"
    printf 'quickstart: cloning rustrepeater into %s …\n' "$INSTALL_DIR" >&2
    if ! git clone --depth 1 "$GITLAB_URL" "$INSTALL_DIR" 2>/dev/null; then
        git clone --depth 1 "$GITHUB_URL" "$INSTALL_DIR" || die "clone failed from both $GITLAB_URL and $GITHUB_URL"
    fi
fi
cd "$INSTALL_DIR"

# ---------------------------------------------------------------- password --

gen_password() {
    if have openssl; then openssl rand -base64 24
    else head -c 18 /dev/urandom | od -An -tx1 | tr -d ' \n'; fi
}

# Reuse an existing credential instead of locking the operator out.
existing_password() {
    [ -f .env ] && sed -n 's/^RR_ADMIN_PASSWORD=//p' .env | head -n 1
}
PASSWORD_REUSED=0
if [ -z "$PASSWORD" ]; then
    PASSWORD=$(existing_password || true)
    [ -n "$PASSWORD" ] && PASSWORD_REUSED=1
fi
[ -n "$PASSWORD" ] || PASSWORD=$(gen_password)
[ -n "$PASSWORD" ] || die "could not generate a password"

# ------------------------------------------------------------------- config --

# Insert a [radio.spi] block into the seed, before the commented-out
# [radio.usb] lines — after `sf_bias`, so the seed's [radio] keys stay in
# [radio] and the block's keys land in [radio.spi] and nowhere else.
add_spi_block() { # add_spi_block <file>
    local reset busy irq en
    if [ "$SPI_SLOT" = 1 ]; then reset=16; busy=24; irq=22; en="[12, 13]"
    else reset=24; busy=19; irq=18; en="[26, 23]"; fi
    awk -v dev="$SPI_DEVICE" -v chip="$SPI_CHIP" -v r="$reset" -v b="$busy" -v i="$irq" -v en="$en" '
        function spi_block() {
            print ""; print "[radio.spi]"
            print "device = \"" dev "\""
            print "gpio_chip = \"" chip "\""
            print "speed_hz = 1000000"
            print "reset = " r
            print "busy = " b
            print "irq = " i
            print "en_pins = " en
        }
        /^backend = "ch341"/ { print "backend = \"spidev\""; next }
        /^# \[radio\.usb\]/ && !done { spi_block(); done = 1 }
        { print }
        END { if (!done) spi_block() }
    ' "$1" > "$1.tmp" && mv "$1.tmp" "$1"
}

seed_config() { # seed_config <seed-file> <dest>
    local seed=$1 dest=$2
    if [ -f "$dest" ] && [ "$FORCE" = 0 ]; then
        printf 'quickstart: keeping existing %s (pass --force to replace it)\n' "$dest" >&2
        printf 'quickstart: --bind/--port do not apply to an existing config — edit its [web] listen by hand\n' >&2
        return 0
    fi
    [ -f "$dest" ] && cp "$dest" "$dest.bak-$(date +%Y%m%d-%H%M%S)"
    mkdir -p "$(dirname "$dest")" state
    cp "$seed" "$dest"
    case "$RADIO" in
        spi) add_spi_block "$dest" ;;  # awk's mv replaces the file, so chmod after
    esac
    chmod 0600 "$dest"
    if [ "$METHOD" = native ]; then
        # Native: no compose to pass RR_ADMIN_PASSWORD, no /var/lib volume.
        # The password becomes an Argon2id hash in the file (below); state
        # lives beside the config, relative to the directory the daemon
        # is started from.
        sed -i -e "s|^listen = .*|listen = \"$BIND:$PORT\"|" \
               -e 's|/var/lib/rustrepeater/|state/|g' \
               -e '/^admin_password_env/d' "$dest"
    fi
}

# -------------------------------------------------------------------- docker --

write_env() { # write_env <extra KEY=VALUE lines on stdin>
    local tmp extra
    extra=$(cat)
    tmp=$(mktemp ./.env.tmp.XXXXXX)
    {
        printf '# rustrepeater — written by scripts/quickstart.sh. Gitignored; holds the admin password.\n'
        printf 'RR_ADMIN_PASSWORD=%s\n' "$PASSWORD"
        printf 'RR_WEB_BIND=%s\n' "$BIND"
        printf 'RR_WEB_PORT=%s\n' "$PORT"
        printf 'RR_SIM_BIND=%s\n' "$BIND"
        printf 'RR_SIM_PORT=%s\n' "$PORT"
        printf '%s' "$extra"
    } > "$tmp"
    chmod 0600 "$tmp" && mv "$tmp" .env
}

resolve_radio_node() { # prints the /dev/bus/usb/BBB/DDD node, or nothing
    [ -x container/radio-node.sh ] || return 1
    container/radio-node.sh --show 2>/dev/null | awk '/^node/{print $2; exit}'
}

install_udev_rule() { # best-effort; the sysfs fallback in radio-node.sh works without it
    [ -f /etc/udev/rules.d/99-rustrepeater-radio.rules ] && return 0
    if have sudo && sudo -n true 2>/dev/null; then
        sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/ &&
        sudo udevadm control --reload-rules && sudo udevadm trigger &&
        printf 'quickstart: installed the udev rule — the radio now has a stable name\n' >&2 || true
    else
        warn "udev rule not installed (needs passwordless sudo). One-time manual step:"
        printf '  sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/\n  sudo udevadm control --reload-rules && sudo udevadm trigger\n' >&2
    fi
}

compose_args() { # compose_args — prints the docker compose invocation for this radio
    if [ "$RADIO" = spi ]; then
        printf '%s\n' "docker compose -f docker-compose.yml -f docker-compose.spi.yml --profile radio"
    elif [ "$RADIO" = sim ]; then
        printf '%s\n' "docker compose --profile sim"
    else
        printf '%s\n' "docker compose --profile radio"
    fi
}

wait_for_dashboard() { # wait_for_dashboard <url> — any HTTP answer proves the API is up
    local url=$1 i
    if ! have curl; then
        sleep 10; return 0
    fi
    for i in $(seq 1 24); do
        if curl -s -o /dev/null -w '%{http_code}' -u "admin:$PASSWORD" --max-time 5 "$url/api/status" 2>/dev/null | grep -qE '^[0-9]{3}$'; then
            return 0
        fi
        sleep 5
    done
    warn "dashboard did not answer at $url after ~2 min — check: $(compose_args) logs"
    return 1
}

run_docker() {
    have docker || die "docker not found — install Docker, or re-run with --method native"
    docker compose version >/dev/null 2>&1 || die "docker compose plugin not found (docker compose version failed)"
    docker info >/dev/null 2>&1 || die "docker daemon not reachable (start it, or add your user to the docker group and re-login)"

    case "$RADIO" in
        sim) write_env </dev/null ;;
        spi)
            write_env <<EOF
RR_SPI_DEVICE=$SPI_DEVICE
RR_SPI_CHIP=$SPI_CHIP
EOF
            ;;
        usb)
            install_udev_rule
            local node
            node=$(resolve_radio_node || true)
            if [ -n "$node" ]; then
                printf 'RR_RADIO_NODE=%s\n' "$node" | write_env
            elif [ "$NO_START" = 1 ]; then
                warn "no USB adapter resolved — config/.env are written; plug the radio in and re-run to start"
                write_env </dev/null
            else
                die "no unique 1a86:5512 adapter found — plug the radio in (two adapters? resolve one by hand: container/radio-node.sh --show)"
            fi
            ;;
    esac

    [ "$RADIO" = sim ] || seed_config container/config.example.toml config/config.toml

    [ "$NO_START" = 1 ] && { printf 'quickstart: config/.env written, not starting (--no-start)\n' >&2; return 0; }
    printf 'quickstart: building and starting (%s) …\n' "$RADIO" >&2
    # shellcheck disable=SC2086 — compose_args is one intentional word list
    $(compose_args) up -d --build
    wait_for_dashboard "http://$BIND:$PORT" || true
}

# -------------------------------------------------------------------- native --

install_build_deps() {
    have pkg-config && pkg-config --exists libusb-1.0 2>/dev/null && return 0
    if have sudo; then
        if have apt-get; then sudo apt-get update && sudo apt-get install -y build-essential pkg-config libusb-1.0-0-dev && return 0; fi
        if have dnf; then sudo dnf install -y gcc pkgconf-pkg-config libusb1-devel && return 0; fi
        if have pacman; then sudo pacman -S --noconfirm base-devel pkgconf libusb && return 0; fi
    fi
    die "libusb-1.0 development files are missing. Install them, then re-run:
  Debian/Ubuntu: sudo apt-get install -y build-essential pkg-config libusb-1.0-0-dev
  Fedora:        sudo dnf install -y gcc pkgconf-pkg-config libusb1-devel
  Arch:          sudo pacman -S base-devel pkgconf libusb"
}

write_systemd_unit() { # a ready-to-enable unit, printed but not installed for you
    cat > rustrepeater.service <<EOF
[Unit]
Description=rustrepeater LoRa repeater
After=local-fs.target

[Service]
Type=simple
WorkingDirectory=$INSTALL_DIR
ExecStart=$INSTALL_DIR/target/release/rustrepeater monitor $INSTALL_DIR/config/config.toml
Restart=on-failure
RestartSec=5
TimeoutStopSec=15

[Install]
WantedBy=multi-user.target
EOF
    printf 'quickstart: wrote %s — enable it with:\n  sudo cp %s /etc/systemd/system/ && sudo systemctl daemon-reload && sudo systemctl enable --now rustrepeater\n' \
        "$INSTALL_DIR/rustrepeater.service" "$INSTALL_DIR/rustrepeater.service" >&2
}

run_native() {
    have cargo || die "cargo not found — install Rust (https://rustup.rs), or re-run with --method docker"
    install_build_deps
    have npm || warn "npm not found — the dashboard will not be embedded (API still works)"

    local seed=container/config.example.toml
    [ "$RADIO" = sim ] && seed=container/config.sim.toml
    seed_config "$seed" config/config.toml

    printf 'quickstart: building rustrepeater (first build takes a few minutes) …\n' >&2
    cargo build --release -p rr-daemon -p rustmesh-cli

    if ! grep -q '^admin_password_hash' config/config.toml; then
        # Pipe, not --password: the flag would put the password in `ps`.
        printf '%s' "$PASSWORD" | ./target/release/rustrepeater passwd config/config.toml >/dev/null
    else
        warn "config/config.toml already has an admin_password_hash — keeping it; the password above is NOT this run's"
        PASSWORD=""
    fi

    ./target/release/rustrepeater devices config/config.toml >/dev/null ||
        die "generated config does not validate: ./target/release/rustrepeater devices config/config.toml"

    if [ "$RADIO" = usb ] && have sudo && sudo -n true 2>/dev/null; then
        if [ ! -f /etc/udev/rules.d/99-ch341.rules ]; then
            printf 'SUBSYSTEM=="usb", ATTR{idVendor}=="1a86", ATTR{idProduct}=="5512", MODE="0666"\n' | sudo tee /etc/udev/rules.d/99-ch341.rules >/dev/null &&
            sudo udevadm control --reload && sudo udevadm trigger &&
            printf 'quickstart: installed a USB permission rule for 1a86:5512\n' >&2 || true
        fi
    elif [ "$RADIO" = usb ]; then
        warn "USB permission rule not installed (needs passwordless sudo) — see docs/hardware.md, or run as root"
    fi

    [ "$NO_START" = 1 ] && { printf 'quickstart: built, not starting (--no-start)\n' >&2; return 0; }

    if [ "$RADIO" != sim ]; then
        ./target/release/rmesh probe || warn "probe did not confirm the radio — the daemon will still try; see docs/hardware.md"
    fi

    if [ -f rustrepeater.pid ] && kill -0 "$(cat rustrepeater.pid)" 2>/dev/null; then
        warn "a rustrepeater already runs (pid $(cat rustrepeater.pid)) — leaving it alone"
    else
        setsid nohup ./target/release/rustrepeater monitor config/config.toml > rustrepeater.log 2>&1 &
        echo $! > rustrepeater.pid
        wait_for_dashboard "http://$BIND:$PORT" || true
    fi
    write_systemd_unit
}

# ---------------------------------------------------------------------- main --

case "$METHOD" in docker) run_docker ;; native) run_native ;; esac

if [ "$NO_START" = 1 ]; then
    printf '\n========================================================================\n quickstart wrote the config — not started (--no-start)\n========================================================================\n'
else
    printf '\n========================================================================\n rustrepeater is up (monitor mode — RX only, nothing transmits yet)\n========================================================================\n'
fi
cat <<EOF
 Dashboard : http://$BIND:$PORT/
 User      : admin
 Password  : ${PASSWORD:-<already set in config/config.toml — use 'rustrepeater passwd'>}$( [ "$PASSWORD_REUSED" = 1 ] && printf '  (reused from .env)' )
 Method    : $METHOD / $RADIO
 Config    : $( [ "$METHOD" = docker ] && [ "$RADIO" = sim ] && echo "baked sim seed (no host config)" || echo "$INSTALL_DIR/config/config.toml" )

 Next steps:
   1. Sign in, then /channels — add your channel key(s).
   2. /slots — check the scan plan for your region (US presets ship by default).
   3. Flip the sidebar mode from monitor to relay when you are ready.
   4. Identity broadcasts and MQTT stay off until you arm them.

 Stop:   $( [ "$METHOD" = docker ] && echo "$(compose_args) down" || echo "kill \$(cat rustrepeater.pid)" )
 Replug: $( [ "$METHOD" = docker ] && [ "$RADIO" = usb ] && echo "re-run ./scripts/quickstart.sh (it re-resolves the device node)" || echo "restart the daemon" )
========================================================================
EOF