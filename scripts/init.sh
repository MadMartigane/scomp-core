#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

CONFIG_FILE="scomp.toml"
EXAMPLE_FILE="scomp.example.toml"

if [[ ! -f "$EXAMPLE_FILE" ]]; then
  echo "Error: $EXAMPLE_FILE not found." >&2
  exit 1
fi

read_toml_value() {
  local file="$1"
  local path="$2"
  local default="$3"
  python3 - "$file" "$path" "$default" <<'PY'
import sys, tomllib

file_path, key_path, default = sys.argv[1], sys.argv[2], sys.argv[3]
try:
    with open(file_path, "rb") as f:
        data = tomllib.load(f)
except FileNotFoundError:
    print(default)
    sys.exit(0)

cur = data
for part in key_path.split("."):
    if isinstance(cur, dict) and part in cur:
        cur = cur[part]
    else:
        print(default)
        sys.exit(0)

print(cur if cur is not None else default)
PY
}

SOURCE_FILE="$EXAMPLE_FILE"
if [[ -f "$CONFIG_FILE" ]]; then
  SOURCE_FILE="$CONFIG_FILE"
  echo "=== Updating $CONFIG_FILE ==="
else
  echo "=== Initializing $CONFIG_FILE (first run) ==="
fi
echo "(Press Enter to keep the value shown in brackets.)"
echo

cur_harness="$(read_toml_value "$SOURCE_FILE" "default_harness" "omp")"
cur_perm="$(read_toml_value "$SOURCE_FILE" "assistant.permission_default" "reject")"
cur_http_bind="$(read_toml_value "$SOURCE_FILE" "http.bind" "127.0.0.1:8787")"
cur_admin_bind="$(read_toml_value "$SOURCE_FILE" "admin.bind" "127.0.0.1:8788")"
cur_db="$(read_toml_value "$SOURCE_FILE" "database" "data/scomp.db")"
cur_hash="$(read_toml_value "$SOURCE_FILE" "admin.password_hash" "")"

# 1. Default harness
echo "1) Default ACP harness:"
echo "   1. omp (omp acp)"
echo "   2. agy (agy acp)"
while true; do
  read -r -p "Choice [current: $cur_harness] (1/2 or Enter): " choice
  case "$choice" in
    "") new_harness="$cur_harness"; break ;;
    1|omp) new_harness="omp"; break ;;
    2|agy) new_harness="agy"; break ;;
    *) echo "Invalid choice. Enter 1, 2, or press Enter." ;;
  esac
done

# 2. Default permission policy
echo
echo "2) Default policy for session/request_permission:"
echo "   1. reject (recommended)"
echo "   2. allow"
while true; do
  read -r -p "Choice [current: $cur_perm] (1/2 or Enter): " choice
  case "$choice" in
    "") new_perm="$cur_perm"; break ;;
    1|reject) new_perm="reject"; break ;;
    2|allow) new_perm="allow"; break ;;
    *) echo "Invalid choice. Enter 1, 2, or press Enter." ;;
  esac
done

# 3. HTTP MCP bind address
echo
read -r -p "3) MCP HTTP listen address [$cur_http_bind]: " input_http_bind
new_http_bind="${input_http_bind:-$cur_http_bind}"

# 4. Admin UI bind address
read -r -p "4) Admin UI listen address [$cur_admin_bind]: " input_admin_bind
new_admin_bind="${input_admin_bind:-$cur_admin_bind}"

# 5. SQLite database path
read -r -p "5) SQLite database path [$cur_db]: " input_db
new_db="${input_db:-$cur_db}"

# 6. Admin password (Argon2)
echo
new_hash="$cur_hash"
while true; do
  if [[ -n "$cur_hash" ]]; then
    read -r -s -p "6) New Admin password (press Enter to keep current): " pass1
    echo
    if [[ -z "$pass1" ]]; then
      break
    fi
  else
    read -r -s -p "6) Admin password (required): " pass1
    echo
    if [[ -z "$pass1" ]]; then
      echo "Password cannot be empty."
      continue
    fi
  fi

  read -r -s -p "   Confirm password: " pass2
  echo
  if [[ "$pass1" != "$pass2" ]]; then
    echo "Passwords do not match. Please try again."
    continue
  fi

  echo "Generating Argon2 hash..."
  new_hash="$(printf '%s\n' "$pass1" | cargo run -q -p scomp-core -- hash-password)"
  unset pass1 pass2
  break
done

if [[ ! -f "$CONFIG_FILE" ]]; then
  cp "$EXAMPLE_FILE" "$CONFIG_FILE"
fi

python3 - "$CONFIG_FILE" "$new_db" "$new_harness" "$new_perm" "$new_http_bind" "$new_admin_bind" "$new_hash" <<'PY'
import re
import sys
import tomllib

cfg_path, db, harness, perm, http_bind, admin_bind, pwd_hash = sys.argv[1:8]

with open(cfg_path, "r", encoding="utf-8") as f:
    lines = f.readlines()

def toml_str(val: str) -> str:
    escaped = val.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'

updates = {
    ("", "database"): toml_str(db),
    ("", "default_harness"): toml_str(harness),
    ("assistant", "permission_default"): toml_str(perm),
    ("http", "bind"): toml_str(http_bind),
    ("admin", "bind"): toml_str(admin_bind),
    ("admin", "password_hash"): toml_str(pwd_hash),
}

section_re = re.compile(r"^\s*\[(?!\[)\s*([^\]#\s][^\]#]*?)\s*\]\s*(?:#.*)?$")
array_section_re = re.compile(r"^\s*\[\[.*\]\]\s*(?:#.*)?$")
kv_re = re.compile(r"^\s*(#?)\s*([A-Za-z0-9_]+)\s*=")

def parse_section_header(line):
    m_sec = section_re.match(line)
    if m_sec:
        return True, m_sec.group(1).strip()
    if array_section_re.match(line):
        return True, None
    return False, None

active_keys = set()
scan_section = ""
for line in lines:
    changed, next_sec = parse_section_header(line)
    if changed:
        scan_section = next_sec
        continue
    m_kv = kv_re.match(line)
    if m_kv and not m_kv.group(1):
        active_keys.add((scan_section, m_kv.group(2)))

section = ""
seen_sections = {""}
seen = set()
out = []

def ensure_newline(buf):
    if buf and not buf[-1].endswith("\n"):
        buf[-1] += "\n"

def flush_section(sec):
    if sec is None:
        return
    missing = [
        f"{key} = {val}\n"
        for (s, key), val in updates.items()
        if s == sec and (s, key) not in seen
    ]
    if not missing:
        return
    trailing = []
    while out and out[-1].strip() == "":
        trailing.append(out.pop())
    ensure_newline(out)
    out.extend(missing)
    for s, key in updates:
        if s == sec:
            seen.add((s, key))
    if trailing:
        out.extend(reversed(trailing))

for line in lines:
    changed, next_sec = parse_section_header(line)
    if changed:
        flush_section(section)
        section = next_sec
        if section is not None:
            seen_sections.add(section)
        out.append(line)
        continue

    m_kv = kv_re.match(line)
    if m_kv:
        is_comment = bool(m_kv.group(1))
        key = m_kv.group(2)
        if (section, key) in updates:
            if (section, key) not in seen and (not is_comment or (section, key) not in active_keys):
                out.append(f"{key} = {updates[(section, key)]}\n")
                seen.add((section, key))
                continue
            if not is_comment:
                continue

    out.append(line)

flush_section(section)

# Append any key belonging to a section never seen in the existing config file
missing_by_sec = {}
for (sec, key), val in updates.items():
    if (sec, key) not in seen and sec not in seen_sections:
        missing_by_sec.setdefault(sec, []).append(f"{key} = {val}\n")

for sec, kvs in missing_by_sec.items():
    if out:
        ensure_newline(out)
        if out[-1].strip() != "":
            out.append("\n")
    out.append(f"[{sec}]\n")
    out.extend(kvs)

rendered = "".join(out)
tomllib.loads(rendered)

with open(cfg_path, "w", encoding="utf-8") as f:
    f.write(rendered)
PY

echo
echo "Configuration saved to $CONFIG_FILE."

echo
echo "Initialization complete. Start the app with: just dev"
