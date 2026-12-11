# HANDOFF — resume the `/ship` run of Scomp Core V1

Temporary file. Delete it (and `docs/handoff/`) in the final commit of the run, before the pull request is merged.

The previous machine (Debian 12 devbox, 3.7 GiB RAM, no swap) was unstable: cargo builds in parallel ran out of memory. This commit freezes the run exactly where it stopped so an agent on another machine can resume it.

## Where the run stands

The run follows the `/ship` workflow (skill `ship` in the N3RDY vault: `.agents/skills/ship/SKILL.md`), which chains `/spec-it`, `/execute`, a signed commit, a push, a pull request and a `thermo-nuclear-review`.

| `/ship` step | State |
|---|---|
| 1. Check the brief | done: card validated by the user ("Go"), see `docs/handoff/BRIEF.md` |
| 2. Prepare the branch | done: `main` = root commit `a684653` (LICENSE, README, .gitignore), `develop` created from `origin/main` |
| 3. Plan | done: `docs/handoff/PLAN.md` (copy of the `/spec-it` plan, tasks T1 to T9) |
| 4. Implement (`/execute`) | step 2 "Parallel implementation" done for T1 to T9; steps 3 to 6 NOT started |
| 5. Commit, push, PR | partial: this WIP commit is pushed on `develop`; NO pull request yet |
| 6. Review | not started |
| 7. Post the findings | not started |
| 8. Final report | not started |

Base: `main` at `a684653a82b4487e31cb3e1b20b43ffba99968dc` (`<baseCommit>`). Branch: `develop`. Start branch: `master` (deleted, the repo was empty).

## What the implementation step produced

Every worker ran its targeted checks with `CARGO_BUILD_JOBS=1` and reported them green:

| Task | Package | Checks reported green |
|---|---|---|
| T1 | workspace root, toolchain, CI | `rustup show active-toolchain` |
| T2 | `scomp-storage` | fmt, clippy `-D warnings`, `cargo test -p scomp-storage` |
| T3 | `scomp-acp-bridge` | fmt, clippy, `cargo test -p scomp-acp-bridge` (6 tests) |
| T4 | `scomp-admin-ui` | wasm32 release build, clippy, fmt |
| T5 | `xtask` | build, clippy, usage on unknown command |
| T6 | README, `scomp.example.toml`, `assistant/`, `skills/scomp-memory` | symlink `assistant/.agents/skills -> ../../skills` resolves |
| T7 | `scomp-admin-api` | fmt, clippy, `cargo test -p scomp-admin-api` |
| T8 | `scomp-core` (binary) | fmt, clippy, 8 config tests, `--version`, `hash-password` |
| T9 | `scomp-e2e` | fmt, clippy, 9 end-to-end tests with the fake ACP agent |

`cargo fmt --all -- --check` passes on the whole workspace. Full workspace clippy, full `cargo test --workspace` and `cargo xtask dist` have NOT run yet: they belong to `/execute` step 6.

Deviations declared by the workers (review them in `/execute` step 3):
- T3: `lib.rs` holds 2 extra unit tests (6 tests instead of 5).
- T4: helper `append(parent, child)` wraps `append_child`.
- T8: the `axum` dependency adds the `middleware` feature; Bearer scheme parsed case-insensitively.
- T9: `scomp-e2e` has no `[lints]` table (cargo warns `missing_lints_inheritance`); the fake agent maps an unknown session to `invalid_params`.
- A duplicate omp instance edited `crates/server-core/src/**` concurrently with the T8 worker. T9 re-ran build, clippy and tests of `scomp-core` afterwards and found no duplicated or half-applied item. The step 3 review of the T8 scope must still read it with that in mind.

## How to resume

Prerequisites on the new machine: rustup stable with `clippy`, `rustfmt` and the `wasm32-unknown-unknown` target (`rust-toolchain.toml` pins them), a C compiler (SQLite is built by `rusqlite` `bundled`), `git` with GPG commit signing (key `A4E740889BF65192`, never SSH signing), `gh` authenticated as `MadMartigane`. Optional: `wasm-opt` (binaryen), `sqlite3`, `omp` and `agy` for the manual checks.

1. `git clone git@github.com:MadMartigane/scomp-core.git && cd scomp-core && git switch develop`.
2. Resume `/execute` at its step 3 "Scoped review", with `docs/handoff/PLAN.md` as the plan and one scope (checks directory = the repo root). The scope diff is `git diff a684653..develop` minus `HANDOFF.md` and `docs/handoff/`. Cycle counter: 0/9. Discard registry: empty. Contract rewrites: none.
3. Run the review/fix loop (steps 3 to 5), then step 6: full validation (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask dist`, and every `[auto]` line of the plan's `## Verification`) and the brief-alignment audit against `docs/handoff/BRIEF.md`.
4. `/ship` step 5, adapted to GitHub (decided with the user):
   - delete `HANDOFF.md` and `docs/handoff/` in the same commit as the last fixes;
   - signed commit on `develop` (subject `feat: ...`, English, body one line `- T<n>: <title>` per plan task), `git verify-commit HEAD`, `git push origin develop` (never force);
   - open the pull request `develop` -> `main` with `gh pr create` (English title and description: Summary, Changes, Decisions, Decisions taken without user input, Validation).
5. `/ship` step 6: `thermo-nuclear-review` on the pull request, commit range `git diff a684653...<head>`, no STOP gate, no phases 7 and 8.
6. `/ship` step 7: post the confirmed findings IN FRENCH on the pull request, as one GitHub review with line comments, through `gh api` (repos/MadMartigane/scomp-core/pulls/<n>/reviews). The Stash scripts of `/ship` do not apply to GitHub. Never post the `to_confirm` or `dropped` findings.
7. `/ship` step 8: final report in French.

Rules that stay binding: no force-push, no rebase, no amend, no change to git config; workers never commit or push; never send `session/prompt` to a real harness during tests (it costs model calls).

## Decisions the user took during the session

They are all recorded in `docs/handoff/BRIEF.md` (`## Décisions` and `## Hypothèses`). The ones most likely to be questioned:
- No skills engine: skills live in `skills/` in the Agent Skills form, and the harness discovers and reloads them.
- ACP is the only way to drive a harness: `omp acp` (target 1) and `agy acp` (target 2), both in V1, even though a Google forum reply says driving `agy acp` from an autonomous harness is not allowed with a personal Google account.
- The MCP server exposes one "macro" tool only: `ask_assistant`. MCP tools are designed in a later phase, with no direct link to skills.
- Security belongs to the harness; Scomp Core is a pass-through whose only policy is the default answer to `session/request_permission` (reject).
- A pull request `develop` -> `main` carries the review comments.
