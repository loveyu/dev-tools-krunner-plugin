#!/usr/bin/env bash
#
# Install the DevTools KRunner runner for the current user.
#
#   ./install.sh
#
# It builds the Vue UI and Rust workspace, copies both binaries to
# ~/.local/bin, installs the KRunner and Worker D-Bus activation services,
# and restarts KRunner. No root required.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WEB_DIR="$SCRIPT_DIR/web/devtools-ui"
PREBUILT=false
if [ ! -f "$SCRIPT_DIR/Cargo.toml" ] \
    && [ -x "$SCRIPT_DIR/devtools-runner" ] \
    && [ -x "$SCRIPT_DIR/devtools-workerd" ]; then
    PREBUILT=true
fi

if [ "$PREBUILT" = false ]; then
    # --- Rust toolchain (user-local; install if missing) ------------------
    if ! command -v cargo >/dev/null 2>&1; then
        # shellcheck disable=SC1091
        [ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
    fi
    if ! command -v cargo >/dev/null 2>&1; then
        echo "==> Installing Rust toolchain (rustup, minimal profile)..."
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
            | sh -s -- -y --profile minimal --no-modify-path
        # shellcheck disable=SC1091
        . "$HOME/.cargo/env"
    fi

    # --- Node.js toolchain (fnm + Node 26 + pnpm) -------------------------
    FNM_BIN="$(command -v fnm || true)"
    if [ -z "$FNM_BIN" ] && [ -x "$HOME/.local/share/fnm/fnm" ]; then
        FNM_BIN="$HOME/.local/share/fnm/fnm"
    fi
    if [ -z "$FNM_BIN" ]; then
        echo "error: fnm is required (Node 26 + pnpm 11)" >&2
        exit 1
    fi

    NODE_VERSION="$("$FNM_BIN" exec --using 26 node --version)"
    if [[ "$NODE_VERSION" != v26.* ]]; then
        echo "error: expected Node 26 from fnm, got $NODE_VERSION" >&2
        exit 1
    fi

    # --- Native WebView build dependencies --------------------------------
    if ! pkg-config --exists gtk+-3.0 webkit2gtk-4.1; then
        echo "error: missing GTK/WebKitGTK development packages" >&2
        echo "install on Debian 13: sudo apt install libgtk-3-dev libwebkit2gtk-4.1-dev" >&2
        exit 1
    fi

    # --- Build ------------------------------------------------------------
    echo "==> Checking and building Vue UI (Node $NODE_VERSION)..."
    "$FNM_BIN" exec --using 26 pnpm --dir "$WEB_DIR" install --frozen-lockfile
    "$FNM_BIN" exec --using 26 pnpm --dir "$WEB_DIR" check

    echo "==> Building Rust workspace (release)..."
    ( cd "$SCRIPT_DIR" && cargo build --release --workspace --locked )
    RUNNER_BIN="$SCRIPT_DIR/target/release/devtools-runner"
    WORKER_BIN="$SCRIPT_DIR/target/release/devtools-workerd"
else
    echo "==> Installing prebuilt DevTools binaries..."
    RUNNER_BIN="$SCRIPT_DIR/devtools-runner"
    WORKER_BIN="$SCRIPT_DIR/devtools-workerd"
fi

if ! command -v tesseract >/dev/null 2>&1; then
    echo "warning: tesseract is not installed; OCR will be disabled" >&2
fi
if ! command -v zbarimg >/dev/null 2>&1; then
    echo "warning: zbarimg is not installed; barcode recognition will be disabled" >&2
fi

# --- Install the binary ---------------------------------------------------
INSTALL_DIR="$HOME/.local/bin"
mkdir -p "$INSTALL_DIR"
install -m 0755 "$RUNNER_BIN" "$INSTALL_DIR/devtools-runner"
install -m 0755 "$WORKER_BIN" "$INSTALL_DIR/devtools-workerd"
echo "==> binaries -> $INSTALL_DIR/devtools-runner, $INSTALL_DIR/devtools-workerd"

DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"

# --- KRunner DBus-runner metadata -----------------------------------------
KRUNNER_DIR="$DATA_HOME/krunner/dbusplugins"
mkdir -p "$KRUNNER_DIR"
install -m 0644 "$SCRIPT_DIR/assets/org.kde.devtools.desktop" "$KRUNNER_DIR/"
echo "==> krunner plugin -> $KRUNNER_DIR/org.kde.devtools.desktop"

# --- DevTools application icon -------------------------------------------
ICON_DIR="$DATA_HOME/icons/hicolor/scalable/apps"
mkdir -p "$ICON_DIR"
install -m 0644 "$SCRIPT_DIR/assets/org.loveyu.DevTools.svg" "$ICON_DIR/"
echo "==> application icon -> $ICON_DIR/org.loveyu.DevTools.svg"

# 安全替换模板占位符并原子写入 0644 文件：
# - desktop 模式：遵守 XDG Desktop Entry 规范（字符串层+引号层双重反斜杠转义，并转义 `%` → `%%`）。
# - dbus 模式：遵守 dbus-daemon/dbus-broker shell 引号解析（单层反斜杠转义，绝不把 `%` 改为 `%%`）。
# 通过环境变量传给 awk，避免 `awk -v` 吃掉反斜杠。
render_exec_template() {
    local mode="$1"
    local template="$2"
    local placeholder="$3"
    local exec_path="$4"
    local destination="$5"
    local escaped_exec="$exec_path"
    if [ "$mode" = "desktop" ]; then
        escaped_exec="${escaped_exec//\\/\\\\\\\\}"
        escaped_exec="${escaped_exec//\"/\\\\\"}"
        escaped_exec="${escaped_exec//\$/\\\\\$}"
        escaped_exec="${escaped_exec//\`/\\\\\`}"
        escaped_exec="${escaped_exec//%/%%}"
    else
        escaped_exec="${escaped_exec//\\/\\\\}"
        escaped_exec="${escaped_exec//\"/\\\"}"
        escaped_exec="${escaped_exec//\$/\\\$}"
        escaped_exec="${escaped_exec//\`/\\\`}"
    fi
    local quoted_exec="\"$escaped_exec\""
    local tmp_file="${destination}.tmp.$$"
    KEY="$placeholder" VAL="$quoted_exec" awk '
        BEGIN { key = ENVIRON["KEY"]; val = ENVIRON["VAL"] }
        {
            while ((idx = index($0, key)) > 0) {
                $0 = substr($0, 1, idx - 1) val substr($0, idx + length(key))
            }
            print
        }
    ' "$template" > "$tmp_file"
    chmod 0644 "$tmp_file"
    mv -f "$tmp_file" "$destination"
}

# --- Standalone application launcher (works without KRunner) --------------
APPLICATIONS_DIR="$DATA_HOME/applications"
mkdir -p "$APPLICATIONS_DIR"
render_exec_template \
    "desktop" \
    "$SCRIPT_DIR/assets/org.loveyu.DevTools.desktop.in" \
    "@WORKER_EXEC@" \
    "$INSTALL_DIR/devtools-workerd" \
    "$APPLICATIONS_DIR/org.loveyu.DevTools.desktop"
echo "==> application launcher -> $APPLICATIONS_DIR/org.loveyu.DevTools.desktop"
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APPLICATIONS_DIR" >/dev/null 2>&1 || true
fi
if command -v kbuildsycoca6 >/dev/null 2>&1; then
    kbuildsycoca6 --noincremental >/dev/null 2>&1 || true
fi

# --- D-Bus activation service (substitute the absolute binary path) -------
DBUS_DIR="$DATA_HOME/dbus-1/services"
mkdir -p "$DBUS_DIR"
render_exec_template \
    "dbus" \
    "$SCRIPT_DIR/assets/org.kde.devtools.service" \
    "@EXEC@" \
    "$INSTALL_DIR/devtools-runner" \
    "$DBUS_DIR/org.kde.devtools.service"
echo "==> dbus service -> $DBUS_DIR/org.kde.devtools.service"
render_exec_template \
    "dbus" \
    "$SCRIPT_DIR/assets/org.loveyu.DevTools.service" \
    "@WORKER_EXEC@" \
    "$INSTALL_DIR/devtools-workerd" \
    "$DBUS_DIR/org.loveyu.DevTools.service"
echo "==> dbus service -> $DBUS_DIR/org.loveyu.DevTools.service"

# --- Make sure DBus-activated services can reach the Wayland/X display ----
# (Plasma imports these at login; this is an idempotent safety net.)
dbus-update-activation-environment \
    WAYLAND_DISPLAY DISPLAY XAUTHORITY XDG_SESSION_TYPE >/dev/null 2>&1 || true

# --- Stop any running instance so the fresh binary / activation is used ---
if command -v qdbus6 >/dev/null 2>&1; then
    qdbus6 org.loveyu.DevTools /org/loveyu/DevTools org.loveyu.DevTools.Quit >/dev/null 2>&1 || true
fi
if command -v pkill >/dev/null 2>&1; then
    pkill -u "$(id -u)" -x devtools-runner >/dev/null 2>&1 || true
    pkill -u "$(id -u)" -f "^${INSTALL_DIR}/devtools-workerd([[:space:]]|\$)" >/dev/null 2>&1 || true
elif command -v killall >/dev/null 2>&1; then
    killall -u "$(id -un)" devtools-runner >/dev/null 2>&1 || true
    killall -u "$(id -un)" devtools-workerd >/dev/null 2>&1 || true
fi
sleep 0.3

# --- Restart KRunner so it picks up the new runner metadata ---------------
if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    if command -v systemctl >/dev/null 2>&1 \
        && systemctl --user cat plasma-krunner.service >/dev/null 2>&1; then
        # Plasma 6 由 systemd 按需激活 krunner：仅在活跃时重启，空闲时避免脱离 systemd 拉起孤立进程。
        if systemctl --user is-active --quiet plasma-krunner.service 2>/dev/null; then
            systemctl --user restart plasma-krunner.service >/dev/null 2>&1 || true
        fi
    elif command -v krunner >/dev/null 2>&1; then
        if command -v kquitapp6 >/dev/null 2>&1; then
            kquitapp6 krunner >/dev/null 2>&1 || true
        fi
        sleep 1
        if ! command -v qdbus6 >/dev/null 2>&1 \
            || ! qdbus6 org.kde.krunner /App >/dev/null 2>&1; then
            ( setsid krunner -d >/dev/null 2>&1 & ) || true
            sleep 1
        fi
    fi
fi

cat <<EOF

Installed. Open KRunner (Alt+Space) and try:
    date        (or time / da / tim)
    json        (when the clipboard contains valid JSON)
    convert     (or cv, with text in the clipboard)
    ocr         (local image text recognition)
    barcode     (or bar / qr / qrcode)
    compress    (or squoosh / image-compress / imgcompress)
    editor      (or image-editor / edit-image / imageedit / imgedit)
    watermark   (or wm / image-watermark)
    crypto      (or encrypt / decrypt / aes)
    exif        (or metadata / mediainfo)
    color       (or picker / eyedropper)
Press Enter to copy the selected value.

Open Worker settings directly:
    $INSTALL_DIR/devtools-workerd --settings

Open the standalone launcher (also works without KRunner):
    $INSTALL_DIR/devtools-workerd --launcher

To open KRunner filtered to this runner from a terminal:
    qdbus6 org.kde.krunner /App org.kde.krunner.App.querySingleRunner org.kde.devtools date
EOF
