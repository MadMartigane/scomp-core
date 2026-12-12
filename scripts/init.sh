#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

CONFIG_FILE="$ROOT_DIR/scomp.toml"

# Read current values from scomp.toml (or defaults when absent); abort on parse/validation errors.
INIT_INFO="$(cargo run --locked -q -p scomp-core -- --config "$CONFIG_FILE" init --show)"

CONFIG_EXISTS="false"
CUR_DATABASE="data/scomp.db"
CUR_HARNESS="omp"
CUR_PERMISSION_DEFAULT="reject"
CUR_HTTP_BIND="127.0.0.1:8787"
CUR_ADMIN_BIND="127.0.0.1:8788"
HAS_PW_HASH="false"
HARNESS_NAMES=()
HARNESS_CMDS=()

while IFS='=' read -r key value; do
    case "$key" in
        exists) CONFIG_EXISTS="$value" ;;
        database) CUR_DATABASE="$value" ;;
        default_harness) CUR_HARNESS="$value" ;;
        permission_default) CUR_PERMISSION_DEFAULT="$value" ;;
        http_bind) CUR_HTTP_BIND="$value" ;;
        admin_bind) CUR_ADMIN_BIND="$value" ;;
        has_password) HAS_PW_HASH="$value" ;;
        harness) HARNESS_NAMES+=("$value") ;;
        harness_cmd) HARNESS_CMDS+=("$value") ;;
    esac
done <<< "$INIT_INFO"

if [ "${#HARNESS_NAMES[@]}" -eq 0 ]; then
    echo "Error: no harnesses defined in [harnesses]." >&2
    exit 1
fi

echo "=== Scomp Core Initialization ==="
if [ "$CONFIG_EXISTS" = "true" ]; then
    echo "Existing configuration detected (scomp.toml) — press Enter to keep current values."
else
    echo "First-time initialization: creating scomp.toml and the data/ directory."
fi
echo ""

# 1. Default harness (interactive menu preserving any configured harness)
echo "1) Default ACP harness:"
DEFAULT_CHOICE=""
CHOICE_RANGE=""
for i in "${!HARNESS_NAMES[@]}"; do
    idx=$((i + 1))
    name="${HARNESS_NAMES[$i]}"
    echo "   [$idx] $name"
    if [ -n "$CHOICE_RANGE" ]; then
        CHOICE_RANGE="$CHOICE_RANGE/$idx"
    else
        CHOICE_RANGE="$idx"
    fi
    if [ "$name" = "$CUR_HARNESS" ]; then
        DEFAULT_CHOICE="$idx"
    fi
done

while true; do
    if [ -n "$DEFAULT_CHOICE" ]; then
        read -r -p "Choice [$CHOICE_RANGE] (current: $CUR_HARNESS, default: $DEFAULT_CHOICE): " HARNESS_CHOICE
        HARNESS_CHOICE="${HARNESS_CHOICE:-$DEFAULT_CHOICE}"
    else
        read -r -p "Choice [$CHOICE_RANGE] (current: $CUR_HARNESS): " HARNESS_CHOICE
        if [ -z "$HARNESS_CHOICE" ]; then
            DEFAULT_HARNESS="$CUR_HARNESS"
            break
        fi
    fi

    SELECTED_HARNESS=""
    for i in "${!HARNESS_NAMES[@]}"; do
        idx=$((i + 1))
        name="${HARNESS_NAMES[$i]}"
        if [ "$HARNESS_CHOICE" = "$idx" ] || [ "$HARNESS_CHOICE" = "$name" ]; then
            SELECTED_HARNESS="$name"
            break
        fi
    done

    if [ -n "$SELECTED_HARNESS" ]; then
        DEFAULT_HARNESS="$SELECTED_HARNESS"
        break
    fi
    echo "Invalid choice. Enter a number [$CHOICE_RANGE] or a configured harness name."
done

# 2. Default permission policy
echo "2) Default permission policy (session/request_permission):"
echo "   [1] reject (recommended)"
echo "   [2] allow"
PERM_DEFAULT_CHOICE="1"
if [ "$CUR_PERMISSION_DEFAULT" = "allow" ]; then
    PERM_DEFAULT_CHOICE="2"
fi
while true; do
    read -r -p "Choice [1/2] (current: $CUR_PERMISSION_DEFAULT, default: $PERM_DEFAULT_CHOICE): " PERM_CHOICE
    PERM_CHOICE="${PERM_CHOICE:-$PERM_DEFAULT_CHOICE}"
    case "$PERM_CHOICE" in
        1|reject) PERMISSION_DEFAULT="reject"; break ;;
        2|allow) PERMISSION_DEFAULT="allow"; break ;;
        *) echo "Invalid choice. Enter 1, 2, reject, or allow." ;;
    esac
done

# 3. HTTP MCP bind
read -r -p "3) MCP HTTP listen address [$CUR_HTTP_BIND]: " HTTP_BIND
HTTP_BIND="${HTTP_BIND:-$CUR_HTTP_BIND}"

# 4. Admin UI/API bind
read -r -p "4) Admin UI/API listen address [$CUR_ADMIN_BIND]: " ADMIN_BIND
ADMIN_BIND="${ADMIN_BIND:-$CUR_ADMIN_BIND}"

# 5. SQLite database path
read -r -p "5) SQLite database path [$CUR_DATABASE]: " DATABASE
DATABASE="${DATABASE:-$CUR_DATABASE}"

# 6. Admin password
NEW_PASSWORD_HASH=""
while true; do
    if [ "$HAS_PW_HASH" = "true" ]; then
        read -r -s -p "6) Admin password (press Enter to keep current): " ADMIN_PW
        echo ""
        if [ -z "$ADMIN_PW" ]; then
            break
        fi
    else
        read -r -s -p "6) Admin password (required): " ADMIN_PW
        echo ""
        if [ -z "$ADMIN_PW" ]; then
            echo "Admin password is required."
            continue
        fi
    fi

    read -r -s -p "   Confirm Admin password: " ADMIN_PW_CONFIRM
    echo ""
    if [ "$ADMIN_PW" != "$ADMIN_PW_CONFIRM" ]; then
        echo "Passwords do not match, please try again."
        continue
    fi

    echo "   Hashing password with Argon2..."
    NEW_PASSWORD_HASH="$(printf '%s\n' "$ADMIN_PW" | cargo run --locked -q -p scomp-core -- hash-password)"
    break
done

INIT_ARGS=(
    --config "$CONFIG_FILE"
    init
    --database "$DATABASE"
    --default-harness "$DEFAULT_HARNESS"
    --permission-default "$PERMISSION_DEFAULT"
    --http-bind "$HTTP_BIND"
    --admin-bind "$ADMIN_BIND"
)
if [ -n "$NEW_PASSWORD_HASH" ]; then
    INIT_ARGS+=(--password-hash-stdin)
    printf '%s\n' "$NEW_PASSWORD_HASH" | cargo run --locked -q -p scomp-core -- "${INIT_ARGS[@]}"
else
    cargo run --locked -q -p scomp-core -- "${INIT_ARGS[@]}"
fi

mkdir -p "$(dirname "$DATABASE")"

echo ""
echo "Configuration written to scomp.toml:"
echo "  - Default harness    : $DEFAULT_HARNESS"
echo "  - Default permission : $PERMISSION_DEFAULT"
echo "  - MCP HTTP           : http://$HTTP_BIND/mcp"
echo "  - Admin UI/API       : http://$ADMIN_BIND/"
echo "  - SQLite database    : $DATABASE"

HARNESS_CMD="$DEFAULT_HARNESS"
for i in "${!HARNESS_NAMES[@]}"; do
    if [ "${HARNESS_NAMES[$i]}" = "$DEFAULT_HARNESS" ]; then
        HARNESS_CMD="${HARNESS_CMDS[$i]}"
        break
    fi
done

if ! command -v "$HARNESS_CMD" >/dev/null 2>&1; then
    echo ""
    echo "Warning: command '$HARNESS_CMD' was not found in PATH."
fi
