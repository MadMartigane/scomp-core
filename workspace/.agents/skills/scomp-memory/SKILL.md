---
name: scomp-memory
description: Store, recall, list and forget durable facts in the Scomp Core shared memory. Use when the user asks to remember something, asks what was remembered, or when a fact must survive across conversations.
license: MIT
compatibility: Requires the scomp-memory MCP server that Scomp Core attaches to every ACP session.
metadata:
  author: MadMartigane
  version: "1.0"
---

# Scomp memory

The `scomp-memory` MCP server gives a shared memory that survives across conversations.

## Tools

- `recall {key}`: read one entry by exact key. Use it to recall a fact when you know its key.
- `note {key, content}`: create or replace an entry. Use it when the user asks to remember something or when a durable fact appears.
- `search {prefix?}`: list keys, optionally filtered by exact key prefix (prefix-only filtering, not full-text search). Use it to find what was remembered.
- `forget {key}`: remove an entry. Use it when the user asks to forget something or a fact is obsolete.

## Conventions

- Keys follow `<topic>/<subject>` in lowercase kebab-case, for example `preferences/language`.
- Call `search` before `note` to avoid creating a near-duplicate key; update the existing one instead.
- Never store credentials or secrets.
