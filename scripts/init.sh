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
    echo "Erreur : aucun harnais défini dans [harnesses]." >&2
    exit 1
fi

echo "=== Initialisation de Scomp Core ==="
if [ "$CONFIG_EXISTS" = "true" ]; then
    echo "Configuration existante détectée (scomp.toml) — appuie sur Entrée pour conserver les valeurs actuelles."
else
    echo "Première initialisation : création de scomp.toml et du dossier data/."
fi
echo ""

# 1. Default harness (interactive menu preserving any configured harness)
echo "1) Harnais ACP par défaut :"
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
        read -r -p "Choix [$CHOICE_RANGE] (actuel: $CUR_HARNESS, défaut: $DEFAULT_CHOICE) : " HARNESS_CHOICE
        HARNESS_CHOICE="${HARNESS_CHOICE:-$DEFAULT_CHOICE}"
    else
        read -r -p "Choix [$CHOICE_RANGE] (actuel: $CUR_HARNESS) : " HARNESS_CHOICE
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
    echo "Choix invalide. Entre un numéro [$CHOICE_RANGE] ou un nom de harnais défini."
done

# 2. Default permission policy
echo "2) Politique de permission par défaut (session/request_permission) :"
echo "   [1] reject (recommandé)"
echo "   [2] allow"
PERM_DEFAULT_CHOICE="1"
if [ "$CUR_PERMISSION_DEFAULT" = "allow" ]; then
    PERM_DEFAULT_CHOICE="2"
fi
while true; do
    read -r -p "Choix [1/2] (actuel: $CUR_PERMISSION_DEFAULT, défaut: $PERM_DEFAULT_CHOICE) : " PERM_CHOICE
    PERM_CHOICE="${PERM_CHOICE:-$PERM_DEFAULT_CHOICE}"
    case "$PERM_CHOICE" in
        1|reject) PERMISSION_DEFAULT="reject"; break ;;
        2|allow) PERMISSION_DEFAULT="allow"; break ;;
        *) echo "Choix invalide. Entre 1, 2, reject ou allow." ;;
    esac
done

# 3. HTTP MCP bind
read -r -p "3) Adresse d'écoute MCP HTTP [$CUR_HTTP_BIND] : " HTTP_BIND
HTTP_BIND="${HTTP_BIND:-$CUR_HTTP_BIND}"

# 4. Admin UI/API bind
read -r -p "4) Adresse d'écoute Admin UI/API [$CUR_ADMIN_BIND] : " ADMIN_BIND
ADMIN_BIND="${ADMIN_BIND:-$CUR_ADMIN_BIND}"

# 5. SQLite database path
read -r -p "5) Chemin de la base SQLite [$CUR_DATABASE] : " DATABASE
DATABASE="${DATABASE:-$CUR_DATABASE}"

# 6. Admin password
NEW_PASSWORD_HASH=""
while true; do
    if [ "$HAS_PW_HASH" = "true" ]; then
        read -r -s -p "6) Mot de passe Admin (Entrée pour conserver l'actuel) : " ADMIN_PW
        echo ""
        if [ -z "$ADMIN_PW" ]; then
            break
        fi
    else
        read -r -s -p "6) Mot de passe Admin (obligatoire) : " ADMIN_PW
        echo ""
        if [ -z "$ADMIN_PW" ]; then
            echo "Le mot de passe administrateur est obligatoire."
            continue
        fi
    fi

    read -r -s -p "   Confirmer le mot de passe Admin : " ADMIN_PW_CONFIRM
    echo ""
    if [ "$ADMIN_PW" != "$ADMIN_PW_CONFIRM" ]; then
        echo "Les mots de passe ne correspondent pas, recommence."
        continue
    fi

    echo "   Hachage Argon2 du mot de passe..."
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
echo "Configuration écrite dans scomp.toml :"
echo "  - Harnais par défaut : $DEFAULT_HARNESS"
echo "  - Permission défaut  : $PERMISSION_DEFAULT"
echo "  - MCP HTTP           : http://$HTTP_BIND/mcp"
echo "  - Admin UI/API       : http://$ADMIN_BIND/"
echo "  - Base SQLite        : $DATABASE"

HARNESS_CMD="$DEFAULT_HARNESS"
for i in "${!HARNESS_NAMES[@]}"; do
    if [ "${HARNESS_NAMES[$i]}" = "$DEFAULT_HARNESS" ]; then
        HARNESS_CMD="${HARNESS_CMDS[$i]}"
        break
    fi
done

if ! command -v "$HARNESS_CMD" >/dev/null 2>&1; then
    echo ""
    echo "Attention : la commande '$HARNESS_CMD' est introuvable dans le PATH."
fi
