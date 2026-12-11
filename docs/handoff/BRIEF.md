# Brief: Scomp Core V1, serveur MCP autonome en Rust
Dépôt : scomp-core · Workspace : /home/mbaudcho/workspace/scomp-core · Base : main · Branche : develop

## Objectif
Initialiser le dépôt GitHub `MadMartigane/scomp-core` et livrer la V1 de Scomp Core sur `develop`. Une PR fusionne ensuite `develop` dans `main`. La V1 valide le concept de bout en bout :
1. Un client MCP pose une question ouverte à l'assistant personnel de l'utilisateur, avec un seul outil MCP.
2. Scomp Core transmet la question à un harnais d'agent par ACP (Agent Client Protocol), sans la transformer. Les harnais visés sont omp, puis Antigravity (`agy`).
3. Le harnais joue le rôle d'assistant et de coordinateur de sous-agents. Il apporte ses propres skills, ses sous-agents, son modèle et sa sécurité.

Scomp Core garde une mémoire SQLite partitionnée par `sector_id` et fournit une interface d'administration en WASM, dans un binaire unique.

## Périmètre et zones concernées
- Le dépôt est vide. `origin` vaut `git@github.com:MadMartigane/scomp-core.git`, et `gh` est authentifié avec le droit ADMIN.
- Fichiers classiques : `README.md` en anglais, `LICENSE` sous MIT, `.gitignore`, `rust-toolchain.toml`, `rustfmt.toml` et une CI GitHub Actions.
- Workspace Cargo avec 6 crates :
  - `crates/server-core`, le binaire `scomp-core` : serveur MCP et configuration ;
  - `acp-bridge`, client ACP qui pilote le harnais ;
  - `storage` ;
  - `admin-api` ;
  - `admin-ui` ;
  - `xtask`, pour le build.
- Le planner décide du nom exact des crates et de leur découpage, avec la carte blanche du §5 du cahier.
- Hors périmètre : un moteur de skills. Le crate `skills-engine` du cahier disparaît, car le harnais gère ses skills lui-même.
- Le dossier `skills/` du dépôt contient les skills internes de l'agent. Leur forme suit le standard Agent Skills, et le harnais les découvre et les recharge.

## Approche
1. Je crée sur `main` un commit racine signé qui contient `LICENSE`, un `README.md` minimal et `.gitignore`. Je pousse ce commit.
2. Je crée `develop` depuis `main`, puis j'enchaîne `/spec-it` et `/execute`. Les workers appellent `~/.cargo/bin/cargo`.
3. Je fais un commit signé sur `develop`, je le pousse, puis j'ouvre la PR `develop` → `main` avec `gh pr create`.
4. Je lance la revue thermo-nucléaire sur la plage `main...develop`. Je poste les constats confirmés en français sur la PR, sous forme d'une revue GitHub avec des commentaires sur les lignes concernées, via `gh api`.

## Validation
- `cargo fmt --check` passe.
- `cargo clippy --workspace --all-targets -- -D warnings` ne donne aucun avertissement.
- `cargo test --workspace` passe. Les tests d'intégration utilisent un faux agent ACP déterministe, construit dans le dépôt, et couvrent :
  - un client MCP qui appelle `ask_assistant`, par stdio puis par HTTP ;
  - la reprise d'une conversation par `conversation_id` ;
  - le harnais qui lit et écrit la mémoire par le serveur MCP interne ;
  - des écritures SQLite concurrentes ;
  - une demande de permission qui reçoit la réponse par défaut ;
  - l'annulation d'un tour au bout du délai maximal.
- `cargo xtask dist` produit un binaire unique qui embarque l'interface.
- [manuel] Tu poses une vraie question par `ask_assistant` avec `omp acp`, puis avec `agy acp`.
- [manuel] Tu ajoutes un skill dans `skills/`, puis tu vérifies qu'une nouvelle conversation le voit. Cette vérification remplace l'« injection d'un skill à la volée » du jalon 4.

## Décisions
- La branche principale est `main` et la branche de travail est `develop`. Le dépôt local est `~/workspace/scomp-core` (source : tes messages).
- Le dépôt contient le README, la licence MIT, le `.gitignore` et les fichiers classiques. Le périmètre couvre la V1 du cahier, avec les décisions ci-dessous (source : ton message, le cahier).
- Les dépendances vivent dans le dépôt quand c'est possible. La toolchain vient de rustup, déjà installé et dans ton PATH. `sqlite3`, `binaryen`, `gh` et `agy` sont installés (source : tes messages).
- Le dépôt distant passe en SSH, et je garde l'identité et la signature GPG actuelles (source : « vas-y avec tes recommandations »).
- Une PR `develop` → `main` porte la revue, et les constats confirmés y sont postés en commentaires (source : ton message).
- Les skills sont internes à l'agent, et leur forme suit le standard Agent Skills (`SKILL.md` avec un en-tête YAML, `scripts/`, `references/`, `assets/`). Scomp Core n'a pas de moteur de skills : il s'appuie sur ce que le harnais sait faire nativement (source : tes messages).
- Les outils exposés par MCP sont des outils « macro », sans lien direct avec les skills. Ils seront conçus dans une phase ultérieure. La V1 n'en expose qu'un, pour valider le concept : `ask_assistant`, qui reçoit `{ question, conversation_id? }` et renvoie `{ answer, conversation_id }` (source : ton message, ma recommandation non contestée).
- ACP est l'unique mécanisme pour piloter un harnais. omp est la cible n°1, avec `omp acp`. Antigravity est la cible n°2, branchée par `agy acp` dès la V1 (source : tes deux derniers messages).
- La sécurité appartient au harnais, et Scomp Core reste un passe-plat (source : ton message). `scomp.toml` porte seulement une réponse par défaut aux demandes `session/request_permission`, et cette réponse vaut « refuser ».

## Hypothèses
- **Harnais configurable.** `scomp.toml` décrit chaque harnais par sa commande et ses arguments (`omp` + `acp`, `agy` + `acp`), et désigne le harnais par défaut. Un trait Rust isole le harnais, ce qui permet d'ajouter plus tard un mode headless sans toucher au routage.
- **ACP.** Scomp Core cible ACP v1 avec le SDK Rust officiel `agent-client-protocol`. omp a répondu `protocolVersion: 1` à `initialize`.
  - Un seul processus de harnais sert plusieurs tours.
  - Le `conversation_id` correspond à une session ACP, reprise avec `session/load` ou `resume`.
  - Le délai maximal d'un tour est configurable. Au-delà, Scomp Core envoie `session/cancel`.
  - Pendant le tour, Scomp Core envoie des notifications de progression MCP.
- **Dossier de travail des sessions.** Le dossier est configurable. Il contient un `AGENTS.md` qui décrit le rôle d'assistant personnel et de coordinateur, et un lien `.agents/skills` vers `skills/`.
  - omp lit ces deux emplacements : le vault N3RDY en dépend déjà.
  - Je n'ai pas vérifié qu'agy les lit. Si agy les ignore, la configuration du harnais indique ses propres chemins.
- **Mémoire partagée.** Scomp Core passe au harnais son propre serveur MCP interne dans le champ `mcpServers` de `session/new`. omp annonce `mcpCapabilities` HTTP et SSE.
  - Ce serveur interne expose `memory_get`, `memory_set`, `memory_list` et `memory_delete` sur `sector_id = 'global'`.
  - Le client MCP externe ne voit que `ask_assistant`.
- **SDK MCP.** J'utilise le SDK Rust officiel `rmcp` 3.x, qui suit la spécification 2026-07-28 et reste compatible avec 2025-11-25. J'active seulement les options `server`, `transport-io` et `transport-streamable-http-server`.
- **Transports.** Le serveur parle stdio et Streamable HTTP (`POST /mcp`, avec Axum).
  - Le transport HTTP exige un jeton Bearer.
  - Le serveur valide l'en-tête `Origin` et écoute sur `127.0.0.1` par défaut.
- **Stockage.** La crate `rusqlite` compile SQLite dans le binaire (option `bundled`), en mode WAL.
  - Les migrations s'appuient sur `PRAGMA user_version`.
  - La table `memory` reprend le schéma du cahier, avec un index `UNIQUE idx_sector_key`.
  - D'autres tables couvrent les conversations (`conversation_id`, harnais, identifiant de session ACP) et les jetons d'API, dont seul le hash SHA-256 est stocké.
- **Administration.** L'API d'administration écoute sur son propre port.
  - Le mot de passe administrateur est hashé avec Argon2.
  - Une connexion ouvre une session en mémoire.
  - Un jeton d'API se crée, se tourne et se révoque.
  - L'interface affiche aussi la mémoire et les conversations.
- **Interface.** L'interface utilise `wasm-bindgen` et `web-sys`, sans framework.
  - `cargo xtask dist` la construit avec `wasm-bindgen-cli-support` et l'optimise avec `wasm-opt`.
  - `rust-embed` l'embarque dans le binaire.
- **Configuration et documentation.** Un fichier `scomp.toml` porte la configuration, et les variables `SCOMP_*` la surchargent. La licence porte « Copyright (c) 2026 MadMartigane ». La documentation est en anglais.
- **Écart avec le cahier.** Le README note que le §3.2 (découverte de skills par le serveur) et le jalon 2 sont remplacés par la délégation au harnais.

## Questions ouvertes
Aucune.
