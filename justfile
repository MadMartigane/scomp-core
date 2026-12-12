set shell := ["bash", "-euo", "pipefail", "-c"]

# Liste les commandes disponibles
default:
    @just --list

# Initialisation interactive (obligatoire avant le premier `just dev`, relançable à tout moment)
init:
    ./scripts/init.sh

# Vérifie que `just init` a bien été exécuté
[private]
require-init:
    @if [ ! -f scomp.toml ]; then \
        echo "Erreur : scomp.toml est absent. Lance d'abord 'just init'." >&2; \
        exit 1; \
    fi

# Construit l'interface WASM embarquée si absente
[private]
ensure-ui:
    @if [ ! -f target/admin-ui-dist/index.html ]; then \
        echo "Interface WASM absente — construction via 'cargo xtask dist'..."; \
        cargo xtask dist; \
    fi

# Lance le serveur en mode développement (MCP HTTP + Admin UI)
dev: require-init ensure-ui
    SCOMP_LOG="${SCOMP_LOG:-debug}" cargo run --locked -p scomp-core -- --config scomp.toml serve

# Lance le serveur MCP en mode stdio
stdio: require-init
    cargo run --locked -p scomp-core -- --config scomp.toml stdio

# Lance tous les tests du workspace (unitaires, intégration, concurrence, E2E)
test:
    cargo test --locked --workspace

# Vérifie le formatage et les lints Clippy (même niveau strict que la CI)
lint:
    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings

# Formate tout le workspace avec rustfmt
fmt:
    cargo fmt --all

# Construit le binaire autonome release avec l'UI WASM embarquée
dist:
    cargo xtask dist

# Exécute lint + tests rapidement
check: lint test

# Exécute toutes les vérifications CI localement (lint + test + dist)
ci: lint test dist
