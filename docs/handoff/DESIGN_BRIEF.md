Cahier de Conception : Scomp Core — Serveur MCP Autonome (Rust)
(Original design brief from the user. The validated brief card OVERRIDES it where they differ: no skills engine, ACP harness delegation, single MCP tool ask_assistant.)

1. Vision Globale & Objectifs
- Serveur autonome implémentant MCP, intégralement en Rust (performances, sûreté mémoire, prévisibilité).
- Provider-agnostic : pivot d'intégration sans couplage à un fournisseur d'IA ; pont unifié pour orchestrer des abonnements externes et outils tiers (Google Antigravity, interfaces vocales, harnesses comme Hermes ou n8n).
- Sobriété : légèreté binaire, empreinte mémoire minimale au repos, latence imperceptible, élimination stricte de dépendances transitives superflues.
- Pile unifiée Rust (moteur MCP jusqu'à l'UI web), binaire unique.

2. Délégation : carte blanche sur découpage interne, nommage, bibliothèques secondaires. Exigences : Rust idiomatique, clippy sans avertissement non justifié, gestion explicite des erreurs (pas de unwrap()/panic! non contrôlés en production), sécurité typée maximale.

3. Architecture
3.1 Rust édition 2021+, Tokio ; canaux tokio::sync::mpsc pour le multiplexage des requêtes MCP et la communication inter-tâches.
3.2 Conformité MCP (JSON-RPC sur stdio et/ou HTTP). [Skills discovery section superseded by the brief: harness owns skills.] Extensibilité : interface de traits ouverte pour injecter de futurs sous-agents décisionnels ou passerelles d'API distantes sans altérer le moteur de routage.
3.3 Admin : serveur HTTP embarqué (Axum), port dédié ou partagé ; distribution de l'UI compilée, validation des identifiants administratifs, génération/rotation/révocation des jetons d'accès (Bearer). Frontend SPA ultra-légère en WASM depuis Rust ; aucun framework JS (React, Vue, Node.js) dans la chaîne de production ; dépendances de compilation réduites à cargo.

4. Persistance
4.1 SQLite embarqué via rusqlite (ou sqlx), in-process, mode WAL.
4.2 V1 : mémoire générique globale (espace plat) pour valider la communication inter-agents et le stockage d'états. V2 : multi-tenancy par sector_id ; en V1 valeur par défaut 'global' ; migration V2 par paramétrage des requêtes sans modification du schéma physique.
4.3 Schéma indicatif :
- id INTEGER PRIMARY KEY AUTOINCREMENT
- sector_id TEXT NOT NULL DEFAULT 'global'
- key TEXT NOT NULL
- content TEXT NOT NULL
- created_at TEXT NOT NULL (ISO-8601)
- updated_at TEXT NOT NULL (ISO-8601)
Index composite idx_sector_key sur (sector_id, key), unicité du contexte par secteur.

5. Squelette cible (adaptable) : workspace Cargo avec crates/server-core (mcp/, config.rs, main.rs), skills-engine (superseded), storage (memory.rs, migrations/), admin-api (auth.rs, routes.rs), admin-ui (lib.rs, WASM), skills/.

6. Jalons V1
1. Socle & persistance : dépôt, compilation, SQLite embarqué, migrations créant la table avec sector_id='global'.
2. Moteur MCP (boucle asynchrone Tokio) [+ skills discovery superseded by harness delegation over ACP].
3. API d'administration & interface WASM : serveur HTTP, émission/validation de jetons, client WASM compilé.
4. Intégration & recette : tests d'intégration simulant un client MCP externe, accès concurrent SQLite, [injection d'un skill à la volée → manual check via harness].
