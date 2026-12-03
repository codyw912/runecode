# Upstream Sync Automation Runbook: `anomalyco/opencode-rune` -> `codyw912/runecode`

This runbook defines the hybrid soft-fork sync automation between [`anomalyco/opencode-rune`](https://github.com/anomalyco/opencode-rune) (`dev`) and this multi-harness fork (`codyw912/runecode`, default branch `dev`), combining:

1. **GitHub Actions Radar & Fast-Path Verifier:** `.github/workflows/upstream-opencode-rune-sync.yml`
2. **Machine-Readable Divergence Policy:** `docs/upstream-sync/divergence-policy.json`
3. **Local Headless Antigravity (`agy -p`) Runner:** `scripts/sync-upstream-agy.sh`

## 1. Hybrid Soft-Fork Architecture

As `runecode` diverges from `anomalyco/opencode-rune` at the host layer while continuing to benefit from lower-layer `crates/*`, Rune engine bumps, and shared features, syncs follow two routes driven by `docs/upstream-sync/divergence-policy.json`:

1. **Fast path (GitHub Actions, zero AI cost):**
   - Runs automatically when new upstream commits touch only non-boundary, non-diverged paths (`foundation_take` / `selective_triage`) and merge cleanly.
   - Creates `sync/opencode-rune-<short-sha>`, runs `bash scripts/guardrails.sh` and `cargo check` (`agent-gui`, `opencode-desktop`, `session-view --examples`), and opens/updates a **draft PR** against `dev`.
2. **Triage & `agy -p` handoff path (local machine):**
   - Triggered whenever upstream commits touch `boundary_review`, `fork_owned`, or `diverged_skip` paths, hit merge conflicts, or fail `guardrails.sh` / `cargo check`.
   - GitHub Actions opens or updates a single deduplicated **`upstream-sync` Triage Issue** with the commit tier breakdown and exact local commands to run `scripts/sync-upstream-agy.sh`.
   - Because `agy -p` reuses cached credentials from your local OS keychain (never exported into GitHub Secrets), running `scripts/sync-upstream-agy.sh` locally keeps auth compliant and lets `agy` run in two clean phases inside an isolated `git worktree`:
     - **Phase 1 (read-only triage):** `agy -p --mode plan --output-format json --json-schema ...` classifies each upstream commit as `take`, `adapt`, or `skip` and recommends `merge`, `cherry-pick`, or `manual-stop`.
     - **Phase 2 (isolated apply):** Applies the chosen strategy in a temporary worktree on `sync/opencode-rune-<short-sha>` without touching your current working tree.
     - **Phase 3 (independent verification):** The wrapper checks `.denied_actions` (guarding against `agy -p` soft-denying tools while still returning exit 0), independently runs `scripts/guardrails.sh` + `cargo check`, and optionally pushes and opens a **draft PR** (`--draft-pr`).

## 2. Divergence Policy & Conflict Rules

Edit `docs/upstream-sync/divergence-policy.json` as `runecode` evolves:

| Tier in `divergence-policy.json` | Paths | Sync Behavior |
| --- | --- | --- |
| `foundation_take` | `crates/`, `rust-toolchain.toml`, `.cargo/`, `vendor/` | Prefer taking upstream directly. |
| `selective_triage` | `features/`, `plugins/`, `scripts/`, `docs/upstream-sync/` | Take improvements to shared features; skip OpenCode-server-only pieces you don't use. |
| `boundary_review` | `Cargo.toml`, `Cargo.lock`, `AGENTS.md`, `ARCHITECTURE.md`, `README.md`, `apps/desktop/Cargo.toml`, `apps/desktop/src/lib.rs`, packaging scripts | Routes to `agy` triage instead of blind auto-merge (unless `allow_boundary_merge` is set in `workflow_dispatch`). |
| `fork_owned` | `apps/agent-gui/`, `docs/harness-integrations.md`, `server-plugins/`, sync runbook/policy/script/workflow | Never clobber. |
| `diverged_skip` | Add path prefixes here as `runecode` intentionally diverges from upstream surfaces | Automatically flagged for `skip` in both CI radar and `agy` triage so diverged surfaces are never pulled back. |

### Shared boundary resolution rules

- **`Cargo.toml`**: Keep `apps/agent-gui` in `[workspace] members` and `default-members`. Keep every `anomalyco/rune` dependency and `[patch.crates-io]` entry pinned to the **exact same `rev`** (enforced by `scripts/arch-check.sh`).
- **`Cargo.lock`**: Do not hand-merge conflicts; regenerate with `cargo check -p rune-agent-gui` / `cargo update --workspace`.
- **`apps/desktop/Cargo.toml`**: Keep the `agent-gui` path dependency alongside upstream updates.
- **`apps/desktop/src/lib.rs`**: **High-risk semantic boundary.** Preserve the desktop wrapper wiring into the native `agent-gui` host. If upstream refactors startup/window lifecycle here in a way that requires a design decision, stop (`manual-stop`) rather than guessing.
- **Packaging scripts & docs (`AGENTS.md`, `ARCHITECTURE.md`, `README.md`)**: Take upstream improvements while preserving fork-specific packaging and multi-harness references.

## 3. Running Locally with `agy -p`

Prerequisite: `agy` installed and signed in once with an interactive `agy` session, plus `node` (>= 18), `git`, Rust toolchain, and `gh` (when using `--draft-pr`).

```bash
# 1. Read-only triage only (writes JSON summary to .git/upstream-sync-triage-<sha>.json)
bash scripts/sync-upstream-agy.sh --triage-only

# 2. Triage + apply in an isolated worktree + verify (guardrails + cargo check) + open draft PR
bash scripts/sync-upstream-agy.sh --draft-pr

# 3. Sync a specific upstream commit/tag or force selective cherry-pick mode
bash scripts/sync-upstream-agy.sh --ref <upstream-sha> --strategy cherry-pick --draft-pr

# 4. Pin a specific model or keep the worktree on disk for inspection
bash scripts/sync-upstream-agy.sh --model gemini-4-neon-medium --keep-worktree
```

## 4. Triggers & GitHub Settings

`.github/workflows/upstream-opencode-rune-sync.yml` runs on:

- **Weekday schedule:** `cron: "0 14 * * 1-5"` (Mon–Fri 14:00 UTC)
- **Repo events:** `push` to `dev`, `push` of `v*` tags, `release` (`published`)
- **Manual / external dispatch:** `workflow_dispatch` and `repository_dispatch` (`event_type: upstream-opencode-rune-sync`)

> **GitHub repo setting required:** In **Settings → Actions → General → Workflow permissions**, keep **Allow GitHub Actions to create and approve pull requests** enabled.

Manual / external trigger commands:

```bash
# Trigger via workflow_dispatch
gh workflow run upstream-opencode-rune-sync.yml \
  -R codyw912/runecode \
  -f upstream_ref=dev \
  -f create_draft_pr=true

# Trigger from an external upstream watcher/webhook via repository_dispatch
gh api repos/codyw912/runecode/dispatches \
  -f event_type=upstream-opencode-rune-sync \
  -f client_payload[upstream_ref]=dev
```

## 5. Verification & Safety Guardrails

Per `AGENTS.md`, this repository has **no automated tests** — never add `#[test]`, `#[cfg(test)]`, `tests.rs`, `*_tests.rs`, or `tests/`.

Every sync (fast-path CI or local `agy`) must pass:

```bash
bash scripts/guardrails.sh
cargo check -p rune-agent-gui
cargo check -p opencode-desktop
cargo check -p session-view --examples
```

For larger syncs or `anomalyco/rune` rev pin bumps, also run `bash scripts/clippy.sh`.

Hard rules:
- Never push directly to `dev`, never auto-merge PRs, and never force-push shared branches.
- Never extract or store personal Antigravity OAuth tokens in GitHub Secrets.
- Always inspect `.denied_actions` in `agy -p --output-format json` output before trusting `"status": "SUCCESS"`.
- Keep secrets, personal home paths, tailnet hostnames, and real session IDs out of commits, logs, and PR descriptions.

## 6. Standalone Reusable AI Agent Prompt

If you want to run a sync interactively inside an agent session instead of via `scripts/sync-upstream-agy.sh`, paste:

```text
Run the hybrid upstream sync for `codyw912/runecode` against `anomalyco/opencode-rune@dev`.
Follow `AGENTS.md`, `docs/harness-integrations.md`, `docs/upstream-sync/divergence-policy.json`, and `docs/upstream-sync/opencode-rune-sync-runbook.md`.

1. Fetch `origin/dev` and `upstream/dev`. If 0 commits behind, report "Up to date" and stop.
2. Classify every incoming commit against `docs/upstream-sync/divergence-policy.json` into `take`, `adapt`, or `skip` (never pull back paths in `diverged_skip` or overwrite `fork_owned`).
3. Choose `merge` if all commits are `take` or mechanical `adapt` with 0 `skip` commits; choose `cherry-pick` if some commits should be skipped; stop and report if `apps/desktop/src/lib.rs` <-> `apps/agent-gui` needs a human architectural decision.
4. Apply the sync on a dedicated branch `sync/opencode-rune-<10-char-sha>` (never push directly to `dev`), keeping every `anomalyco/rune` pin in `Cargo.toml` synchronized.
5. Verify with `bash scripts/guardrails.sh`, `cargo check -p rune-agent-gui`, `cargo check -p opencode-desktop`, and `cargo check -p session-view --examples` (do NOT add or run automated tests).
6. Open or update a DRAFT pull request against `dev` with the commit triage summary, verification outcomes, and manual smoke-check checklist from `docs/harness-integrations.md`.
```
