#!/usr/bin/env bash
# Local headless Antigravity CLI (`agy -p`) sync & triage runner for codyw912/runecode.
#
# Uses docs/upstream-sync/divergence-policy.json and docs/upstream-sync/opencode-rune-sync-runbook.md
# to triage new commits from anomalyco/opencode-rune and apply them safely in an isolated git worktree
# (never touching your current working tree or pushing directly to dev).
#
# Usage:
#   bash scripts/sync-upstream-agy.sh [options]
#
# Options:
#   --triage-only            Run read-only Phase 1 commit triage (`agy -p --mode plan`) and exit
#   --ref <ref-or-sha>       Upstream ref/SHA on anomalyco/opencode-rune (default from policy: dev)
#   --strategy <mode>        Sync strategy: auto | merge | cherry-pick (default: auto)
#   --model <model>          Optional model passed to `agy -p --model <model>`
#   --triage-timeout <dur>   Timeout for Phase 1 triage (default: 300s)
#   --apply-timeout <dur>    Timeout for Phase 2 apply (default: 600s)
#   --draft-pr               Push sync branch and open/update a draft PR after verification passes
#   --keep-worktree          Keep the temporary worktree after completion for inspection
#   --yes                    Proceed from Phase 1 triage to Phase 2 apply without prompting
#   -h, --help               Show this help

set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
POLICY_FILE="${ROOT}/docs/upstream-sync/divergence-policy.json"
RUNBOOK_FILE="${ROOT}/docs/upstream-sync/opencode-rune-sync-runbook.md"

TRIAGE_ONLY=false
UPSTREAM_REF=""
STRATEGY="auto"
MODEL=""
TRIAGE_TIMEOUT="300s"
APPLY_TIMEOUT="600s"
CREATE_DRAFT_PR=false
KEEP_WORKTREE=false
AUTO_YES=false

usage() {
  sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --triage-only) TRIAGE_ONLY=true; shift ;;
    --ref) UPSTREAM_REF="${2:-}"; shift 2 ;;
    --strategy) STRATEGY="${2:-auto}"; shift 2 ;;
    --model) MODEL="${2:-}"; shift 2 ;;
    --triage-timeout) TRIAGE_TIMEOUT="${2:-300s}"; shift 2 ;;
    --apply-timeout) APPLY_TIMEOUT="${2:-600s}"; shift 2 ;;
    --draft-pr) CREATE_DRAFT_PR=true; shift ;;
    --keep-worktree) KEEP_WORKTREE=true; shift ;;
    --yes) AUTO_YES=true; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$STRATEGY" in
  auto|merge|cherry-pick) ;;
  *) echo "Invalid --strategy '$STRATEGY' (expected auto, merge, or cherry-pick)" >&2; exit 2 ;;
esac

for bin in git node agy; do
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "error: required command '$bin' not found on PATH." >&2
    if [[ "$bin" == "agy" ]]; then
      echo "Install Antigravity CLI and sign in once with an interactive 'agy' session first." >&2
    fi
    exit 1
  fi
done

if [[ "$CREATE_DRAFT_PR" == "true" ]] && ! command -v gh >/dev/null 2>&1; then
  echo "error: --draft-pr requires GitHub CLI ('gh') on PATH." >&2
  exit 1
fi

if [[ ! -f "$POLICY_FILE" ]]; then
  echo "error: missing policy file: $POLICY_FILE" >&2
  exit 1
fi

# Read defaults from divergence-policy.json via Node (no jq dependency required).
eval "$(node -e '
const fs = require("fs");
const p = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
const q = (s) => JSON.stringify(String(s ?? ""));
console.log("UPSTREAM_URL=" + q(p.upstream_url));
console.log("POLICY_UPSTREAM_REF=" + q(p.upstream_ref || "dev"));
console.log("TARGET_BRANCH=" + q(p.target_branch || "dev"));
' "$POLICY_FILE")"

UPSTREAM_REF="${UPSTREAM_REF:-$POLICY_UPSTREAM_REF}"

echo "==> Fetching origin/${TARGET_BRANCH} and upstream/${UPSTREAM_REF}..."
if ! git -C "$ROOT" remote get-url upstream >/dev/null 2>&1; then
  git -C "$ROOT" remote add upstream "$UPSTREAM_URL"
fi
git -C "$ROOT" fetch --no-tags origin "$TARGET_BRANCH"
git -C "$ROOT" fetch --no-tags upstream "$UPSTREAM_REF"

BASE_SHA="$(git -C "$ROOT" rev-parse "origin/${TARGET_BRANCH}")"
UPSTREAM_SHA="$(git -C "$ROOT" rev-parse FETCH_HEAD)"
SHORT_SHA="$(git -C "$ROOT" rev-parse --short=10 "$UPSTREAM_SHA")"
BEHIND_COUNT="$(git -C "$ROOT" rev-list --count "${BASE_SHA}..${UPSTREAM_SHA}")"

if [[ "$BEHIND_COUNT" == "0" ]]; then
  echo "Up to date: origin/${TARGET_BRANCH} already contains ${UPSTREAM_REF} (${SHORT_SHA})."
  exit 0
fi

echo "==> Found ${BEHIND_COUNT} upstream commit(s) (${BASE_SHA:0:10}..${SHORT_SHA})."

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/runecode-sync-${SHORT_SHA}.XXXXXX")"
WORKTREE_DIR=""
cleanup() {
  if [[ -n "$WORKTREE_DIR" && -d "$WORKTREE_DIR" && "$KEEP_WORKTREE" == "false" ]]; then
    git -C "$ROOT" worktree remove --force "$WORKTREE_DIR" >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

# Pre-classify commits deterministically using the shared radar script so CI and agy agree.
PRECLASS_JSON="${TMP_DIR}/preclass.json"
node "${ROOT}/scripts/upstream-rune-radar.mjs" \
  --base "$BASE_SHA" \
  --upstream "$UPSTREAM_SHA" \
  --upstream-ref "$UPSTREAM_REF" \
  --policy "$POLICY_FILE" \
  --json-out "$PRECLASS_JSON"

# Phase 1: Read-only triage with agy -p --mode plan + structured JSON schema.
SCHEMA_FILE="${TMP_DIR}/triage-schema.json"
cat > "$SCHEMA_FILE" <<'EOF'
{
  "type": "object",
  "required": ["recommended_strategy", "summary", "commits"],
  "properties": {
    "recommended_strategy": {
      "type": "string",
      "enum": ["merge", "cherry-pick", "manual-stop"]
    },
    "summary": { "type": "string" },
    "risks": {
      "type": "array",
      "items": { "type": "string" }
    },
    "commits": {
      "type": "array",
      "items": {
        "type": "object",
        "required": ["sha", "disposition", "reason"],
        "properties": {
          "sha": { "type": "string" },
          "disposition": {
            "type": "string",
            "enum": ["take", "adapt", "skip"]
          },
          "reason": { "type": "string" }
        }
      }
    }
  }
}
EOF

TRIAGE_PROMPT="$(cat <<EOF
You are performing Phase 1 (READ-ONLY) upstream sync triage for codyw912/runecode against anomalyco/opencode-rune@${SHORT_SHA}.
Do NOT edit any files and do NOT run shell commands. Read only the files needed for triage.

Read:
- docs/upstream-sync/divergence-policy.json
- docs/upstream-sync/opencode-rune-sync-runbook.md
- docs/harness-integrations.md

Here is the deterministic pre-classification of the ${BEHIND_COUNT} upstream commit(s):
$(cat "$PRECLASS_JSON")

Classify each commit as:
- "take": applies directly (foundation crates/*, Rune rev bumps, shared features/plugins with no fork conflict).
- "adapt": useful for runecode, but touches a boundary file or needs careful preservation of apps/agent-gui / multi-harness wiring.
- "skip": OpenCode-server-only or matches an intentionally diverged area that should not be pulled into runecode.

Set "recommended_strategy":
- "merge" if all commits are "take" or mechanical "adapt" with 0 "skip" commits.
- "cherry-pick" if some commits should be skipped (diverged) while others should be taken/adapted.
- "manual-stop" if upstream refactors the apps/desktop/src/lib.rs <-> apps/agent-gui host boundary in a way that requires a human design decision first.
EOF
)"

echo "==> Phase 1: Running read-only agy triage (--mode plan, timeout ${TRIAGE_TIMEOUT})..."
AGY_TRIAGE_ARGS=(-p "$TRIAGE_PROMPT" --mode plan --output-format json --json-schema "$SCHEMA_FILE" --print-timeout "$TRIAGE_TIMEOUT")
if [[ -n "$MODEL" ]]; then
  AGY_TRIAGE_ARGS+=(--model "$MODEL")
fi

TRIAGE_RAW="${TMP_DIR}/triage-raw.json"
(cd "$ROOT" && agy "${AGY_TRIAGE_ARGS[@]}") > "$TRIAGE_RAW"

TRIAGE_OUT="${ROOT}/.git/upstream-sync-triage-${SHORT_SHA}.json"
eval "$(node -e '
const fs = require("fs");
const [rawPath, outPath] = process.argv.slice(1);
const env = JSON.parse(fs.readFileSync(rawPath, "utf8"));

if (env.status && env.status !== "SUCCESS") {
  console.error("error: agy triage returned non-SUCCESS status:", env.status);
  process.exit(1);
}
if (Array.isArray(env.denied_actions) && env.denied_actions.length > 0) {
  console.error("error: agy triage hit denied_actions:", JSON.stringify(env.denied_actions));
  process.exit(1);
}

const structured = env.structured_output || (env.response ? JSON.parse(env.response) : null);
if (!structured || !Array.isArray(structured.commits)) {
  console.error("error: agy triage did not return structured triage output.");
  process.exit(1);
}

fs.writeFileSync(outPath, JSON.stringify(structured, null, 2));

const counts = { take: 0, adapt: 0, skip: 0 };
for (const c of structured.commits) counts[c.disposition] = (counts[c.disposition] || 0) + 1;

console.error("");
console.error("Triage summary:", structured.summary);
console.error(`Recommended strategy: ${structured.recommended_strategy} (take=${counts.take}, adapt=${counts.adapt}, skip=${counts.skip})`);
for (const c of structured.commits) {
  console.error(`  [${c.disposition.toUpperCase()}] ${c.sha} — ${c.reason}`);
}
if (Array.isArray(structured.risks) && structured.risks.length > 0) {
  console.error("Risks:");
  for (const r of structured.risks) console.error(`  - ${r}`);
}
console.error(`Saved triage JSON: ${outPath}`);

const q = (s) => JSON.stringify(String(s ?? ""));
console.log("REC_STRATEGY=" + q(structured.recommended_strategy));
console.log("TAKE_COUNT=" + counts.take);
console.log("ADAPT_COUNT=" + counts.adapt);
console.log("SKIP_COUNT=" + counts.skip);
' "$TRIAGE_RAW" "$TRIAGE_OUT")"

if [[ "$TRIAGE_ONLY" == "true" ]]; then
  exit 0
fi

EFFECTIVE_STRATEGY="$STRATEGY"
if [[ "$EFFECTIVE_STRATEGY" == "auto" ]]; then
  EFFECTIVE_STRATEGY="$REC_STRATEGY"
fi

if [[ "$EFFECTIVE_STRATEGY" == "manual-stop" ]]; then
  echo "Stopping as recommended by triage (manual architectural decision required). Review: $TRIAGE_OUT" >&2
  exit 2
fi

if [[ "$TAKE_COUNT" == "0" && "$ADAPT_COUNT" == "0" ]]; then
  echo "No applicable commits to sync (all ${SKIP_COUNT} commit(s) marked skip)."
  exit 0
fi

if [[ "$AUTO_YES" == "false" ]]; then
  printf "\nProceed with Phase 2 apply in an isolated worktree using strategy '%s'? [y/N] " "$EFFECTIVE_STRATEGY"
  read -r REPLY
  if [[ ! "$REPLY" =~ ^[Yy]$ ]]; then
    echo "Aborted. Triage output remains at: $TRIAGE_OUT"
    exit 0
  fi
fi

# Phase 2: Create isolated worktree on sync/opencode-rune-<short-sha> so user's main checkout stays clean.
SYNC_BRANCH="sync/opencode-rune-${SHORT_SHA}"
WORKTREE_DIR="${TMP_DIR}/worktree"
echo "==> Creating isolated git worktree on branch '${SYNC_BRANCH}'..."
git -C "$ROOT" worktree add -B "$SYNC_BRANCH" "$WORKTREE_DIR" "$BASE_SHA"

APPLY_PROMPT="$(cat <<EOF
You are executing Phase 2 (APPLY) of the upstream sync automation for codyw912/runecode inside an isolated git worktree on branch ${SYNC_BRANCH}.
Follow AGENTS.md, docs/harness-integrations.md, docs/upstream-sync/divergence-policy.json, and docs/upstream-sync/opencode-rune-sync-runbook.md strictly.

Inputs:
- Upstream commit: ${UPSTREAM_SHA} (${SHORT_SHA}) from anomalyco/opencode-rune@${UPSTREAM_REF}
- Base commit: ${BASE_SHA}
- Strategy: ${EFFECTIVE_STRATEGY}
- Phase 1 triage decisions:
$(cat "$TRIAGE_OUT")

Instructions:
1. If Strategy is "merge":
   - Run \`git merge --no-ff --no-commit ${UPSTREAM_SHA}\`.
   - Resolve mechanical boundary conflicts strictly per Section 2 of docs/upstream-sync/opencode-rune-sync-runbook.md.
   - Keep all fork-owned paths intact (apps/agent-gui/**, docs/harness-integrations.md, server-plugins/**) and keep every anomalyco/rune rev pin in Cargo.toml synchronized.
   - Stage resolved changes and commit with message: \`chore(sync): merge anomalyco/opencode-rune@${SHORT_SHA} into ${TARGET_BRANCH}\`.
2. If Strategy is "cherry-pick":
   - Cherry-pick or port ONLY the commits marked "take" or "adapt" in chronological order (skip every commit marked "skip").
   - Preserve all fork-owned paths and keep every anomalyco/rune rev pin in Cargo.toml synchronized.
   - Commit cleanly on ${SYNC_BRANCH} (preserve upstream commit references in commit messages).
3. Hard constraints:
   - NEVER push to origin or create a PR (the wrapper script verifies and pushes after you finish).
   - NEVER add automated tests (#[test], #[cfg(test)], tests/).
   - NEVER bypass or weaken scripts/guardrails.sh.
   - If you hit an unresolvable architectural conflict at the apps/desktop/src/lib.rs <-> apps/agent-gui boundary, STOP, abort the in-progress merge/cherry-pick, and report the exact conflict details.
EOF
)"

echo "==> Phase 2: Running agy apply (strategy=${EFFECTIVE_STRATEGY}, timeout ${APPLY_TIMEOUT})..."
AGY_APPLY_ARGS=(-p "$APPLY_PROMPT" --output-format json --print-timeout "$APPLY_TIMEOUT")
if [[ -n "$MODEL" ]]; then
  AGY_APPLY_ARGS+=(--model "$MODEL")
fi

APPLY_RAW="${TMP_DIR}/apply-raw.json"
(cd "$WORKTREE_DIR" && agy "${AGY_APPLY_ARGS[@]}") > "$APPLY_RAW"

# Guard against agy -p soft-denied tools returning exit 0 / status SUCCESS.
node -e '
const fs = require("fs");
const env = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
if (env.status && env.status !== "SUCCESS") {
  console.error("error: agy apply returned status:", env.status);
  if (env.response) console.error(env.response);
  process.exit(1);
}
if (Array.isArray(env.denied_actions) && env.denied_actions.length > 0) {
  console.error("error: agy apply hit denied_actions (headless mode cannot prompt):");
  console.error(JSON.stringify(env.denied_actions, null, 2));
  console.error("Approve the needed commands/paths in your agy rules or re-run with --keep-worktree to finish interactively.");
  process.exit(1);
}
if (env.response) {
  console.log("");
  console.log("=== agy apply report ===");
  console.log(env.response);
}
' "$APPLY_RAW"

if [[ -n "$(git -C "$WORKTREE_DIR" status --porcelain)" ]]; then
  echo "error: worktree still has uncommitted changes after agy apply. Re-run with --keep-worktree to inspect." >&2
  KEEP_WORKTREE=true
  echo "Worktree kept at: $WORKTREE_DIR" >&2
  exit 1
fi

COMMITS_ADDED="$(git -C "$WORKTREE_DIR" rev-list --count "${BASE_SHA}..HEAD")"
if [[ "$COMMITS_ADDED" == "0" ]]; then
  echo "error: no commits were created on ${SYNC_BRANCH} (agy may have stopped on an architectural conflict)." >&2
  exit 1
fi

# Phase 3: Independent verification gate outside agy (never trust agent self-report alone).
echo "==> Phase 3: Running independent verification gate..."
(
  cd "$WORKTREE_DIR"
  bash scripts/guardrails.sh
  cargo check -p rune-agent-gui
  cargo check -p opencode-desktop
  cargo check -p session-view --examples
)

echo "==> Verification passed on branch '${SYNC_BRANCH}' (${COMMITS_ADDED} new commit(s))."

if [[ "$CREATE_DRAFT_PR" == "true" ]]; then
  echo "==> Pushing '${SYNC_BRANCH}' and opening/updating draft PR..."
  git -C "$WORKTREE_DIR" fetch origin "+refs/heads/${SYNC_BRANCH}:refs/remotes/origin/${SYNC_BRANCH}" 2>/dev/null || true
  git -C "$WORKTREE_DIR" push --force-with-lease -u origin "$SYNC_BRANCH"

  TRIAGE_MD="$(node -e '
  const fs = require("fs");
  const t = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
  const lines = [t.summary, ""];
  for (const c of t.commits) {
    lines.push(`- **${c.disposition.toUpperCase()}** \`${c.sha}\` — ${c.reason}`);
  }
  console.log(lines.join("\n"));
  ' "$TRIAGE_OUT")"

  PR_TITLE="chore(sync): sync anomalyco/opencode-rune@${SHORT_SHA} (${EFFECTIVE_STRATEGY})"
  PR_BODY="$(cat <<EOF
Upstream sync prepared via \`scripts/sync-upstream-agy.sh\` (\`anomalyco/opencode-rune@${UPSTREAM_REF}\` -> \`${SHORT_SHA}\`, strategy: \`${EFFECTIVE_STRATEGY}\`).

## Triage Summary
${TRIAGE_MD}

## Verification
- [x] \`bash scripts/guardrails.sh\`
- [x] \`cargo check -p rune-agent-gui\`
- [x] \`cargo check -p opencode-desktop\`
- [x] \`cargo check -p session-view --examples\`

## Manual Smoke-Check (\`docs/harness-integrations.md\`)
- [ ] Launch on a machine without OpenCode installed
- [ ] Send two turns in the same project thread and confirm tool result continuity
- [ ] Approve and deny a tool request and verify filesystem effects
- [ ] Cancel mid-turn and reopen the thread to verify native session binding
EOF
)"

  ORIGIN_REPO="$(node -e '
    const u = process.argv[1].trim().replace(/\.git$/, "");
    const m = u.match(/github\.com[:\/]([^\/]+\/[^\/]+)$/);
    if (!m) process.exit(1);
    console.log(m[1]);
  ' "$(git -C "$ROOT" remote get-url origin)")"

  EXISTING_PR="$(gh pr list -R "$ORIGIN_REPO" --head "$SYNC_BRANCH" --base "$TARGET_BRANCH" --json number --jq '.[0].number // empty' 2>/dev/null || true)"
  if [[ -n "$EXISTING_PR" ]]; then
    gh pr edit -R "$ORIGIN_REPO" "$EXISTING_PR" --title "$PR_TITLE" --body "$PR_BODY"
  else
    gh pr create -R "$ORIGIN_REPO" --draft --base "$TARGET_BRANCH" --head "$SYNC_BRANCH" --title "$PR_TITLE" --body "$PR_BODY"
  fi
else
  echo "Branch '${SYNC_BRANCH}' is ready locally. Re-run with --draft-pr or push manually when ready."
fi
