#!/usr/bin/env node
// Deterministic upstream commit classifier for codyw912/runecode against anomalyco/opencode-rune.
// Shared by .github/workflows/upstream-opencode-rune-sync.yml and scripts/sync-upstream-agy.sh.
//
// Usage:
//   node scripts/upstream-rune-radar.mjs \
//     --base <base-sha> --upstream <upstream-sha> \
//     [--upstream-ref dev] [--policy docs/upstream-sync/divergence-policy.json] \
//     [--allow-boundary] [--json-out <file>] [--md-out <file>] [--github-output <file>]

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

function argVal(argv, flag, fallback = "") {
  const i = argv.indexOf(flag);
  return i >= 0 && i + 1 < argv.length ? argv[i + 1] : fallback;
}

const argv = process.argv.slice(2);
const root = execFileSync("git", ["rev-parse", "--show-toplevel"], { encoding: "utf8" }).trim();
const policyRel = argVal(argv, "--policy", "docs/upstream-sync/divergence-policy.json");
const policyPath = path.isAbsolute(policyRel) ? policyRel : path.join(root, policyRel);
const policy = JSON.parse(fs.readFileSync(policyPath, "utf8"));

const baseSpec = argVal(argv, "--base", "HEAD");
const upstreamSpec = argVal(argv, "--upstream", "");
if (!upstreamSpec) {
  console.error("usage: node scripts/upstream-rune-radar.mjs --base <sha> --upstream <sha> [...]");
  process.exit(2);
}

const upstreamRef = argVal(argv, "--upstream-ref", policy.upstream_ref || "dev");
const allowBoundary = argv.includes("--allow-boundary");
const jsonOut = argVal(argv, "--json-out", "");
const mdOut = argVal(argv, "--md-out", "");
const ghOut = argVal(argv, "--github-output", "");

const git = (...args) =>
  execFileSync("git", ["-C", root, ...args], { encoding: "utf8", maxBuffer: 50 * 1024 * 1024 });

const baseSha = git("rev-parse", baseSpec).trim();
const upstreamSha = git("rev-parse", upstreamSpec).trim();
const shortSha = git("rev-parse", "--short=10", upstreamSha).trim();
const behindCount = Number(git("rev-list", "--count", `${baseSha}..${upstreamSha}`).trim());

const tiers = policy.tiers || {};
const matchAny = (file, patterns) =>
  (patterns || []).some((pat) => (pat.endsWith("/") ? file.startsWith(pat) : file === pat));

const counts = {
  foundation_take: 0,
  selective_triage: 0,
  boundary_review: 0,
  fork_owned: 0,
  diverged_skip: 0,
  other_upstream: 0,
};
const touchedBoundary = new Set();
const touchedDiverged = new Set();
const commits = [];

if (behindCount > 0) {
  const raw = git("log", "--reverse", "--format=@@@%H%x1f%cs%x1f%s", "--name-only", `${baseSha}..${upstreamSha}`);
  for (const block of raw.split("@@@").slice(1)) {
    const lines = block.split(/\r?\n/);
    const [sha, date, subject] = (lines[0] || "").split("\x1f");
    if (!sha) continue;
    const files = lines.slice(1).map((l) => l.trim()).filter(Boolean);
    const buckets = new Set();
    for (const f of files) {
      if (matchAny(f, tiers.diverged_skip)) {
        buckets.add("diverged_skip");
        touchedDiverged.add(f);
      } else if (matchAny(f, tiers.fork_owned)) {
        buckets.add("fork_owned");
        touchedDiverged.add(f);
      } else if (matchAny(f, tiers.boundary_review)) {
        buckets.add("boundary_review");
        touchedBoundary.add(f);
      } else if (matchAny(f, tiers.foundation_take)) {
        buckets.add("foundation_take");
      } else if (matchAny(f, tiers.selective_triage)) {
        buckets.add("selective_triage");
      } else {
        buckets.add("other_upstream");
      }
    }
    for (const b of buckets) counts[b] = (counts[b] || 0) + 1;
    commits.push({
      sha: sha.slice(0, 10),
      full_sha: sha,
      date: date || "",
      subject: subject || "",
      buckets: [...buckets].sort(),
      files: files.slice(0, 40),
      file_count: files.length,
    });
  }
}

const getRuneRev = (spec) => {
  try {
    const text = git("show", `${spec}:Cargo.toml`);
    const m = text.match(/github\.com\/anomalyco\/rune[^\n]*rev\s*=\s*"([^"]+)"/);
    return m ? m[1] : "";
  } catch {
    return "";
  }
};

const localRuneRev = getRuneRev(baseSha);
const upstreamRuneRev = getRuneRev(upstreamSha);
const runeRevChanged = localRuneRev !== upstreamRuneRev;
const hasDiverged = touchedDiverged.size > 0;
const hasBoundary = touchedBoundary.size > 0;
const needsAgyTriage = behindCount > 0 && (hasDiverged || (hasBoundary && !allowBoundary));

const report = {
  upstream_repo: policy.upstream_repo,
  upstream_url: policy.upstream_url,
  upstream_ref: upstreamRef,
  target_branch: policy.target_branch || "dev",
  base_sha: baseSha,
  upstream_sha: upstreamSha,
  short_sha: shortSha,
  behind_count: behindCount,
  rune_rev_local: localRuneRev,
  rune_rev_upstream: upstreamRuneRev,
  rune_rev_changed: runeRevChanged,
  needs_agy_triage: needsAgyTriage,
  tier_counts: counts,
  touched_boundary: [...touchedBoundary].sort(),
  touched_diverged: [...touchedDiverged].sort(),
  commits,
};

const mdLines = [
  `### Upstream Sync Radar (\`${policy.upstream_repo}@${upstreamRef}\`)`,
  "",
  `- **Upstream head:** \`${shortSha}\` (\`${upstreamSha}\`)`,
  `- **Commits behind:** \`${behindCount}\``,
  `- **\`anomalyco/rune\` rev pin changed:** \`${runeRevChanged}\` (\`${localRuneRev || "none"}\` -> \`${upstreamRuneRev || "none"}\`)`,
  `- **Route:** ${behindCount === 0 ? "Up to date" : needsAgyTriage ? "Triage handoff (`agy -p`)" : "Clean fast-path auto-merge -> draft PR"}`,
  "",
  "#### Commits by Policy Tier",
  `- \`foundation_take\` (\`crates/*\`, toolchain, vendor): **${counts.foundation_take}**`,
  `- \`selective_triage\` (\`features/*\`, \`plugins/*\`, \`scripts/*\`): **${counts.selective_triage}**`,
  `- \`boundary_review\` (shared fork boundary files): **${counts.boundary_review}**`,
  `- \`diverged_skip\` / \`fork_owned\`: **${counts.diverged_skip + counts.fork_owned}**`,
  `- \`other_upstream\`: **${counts.other_upstream}**`,
];

if (report.touched_boundary.length > 0) {
  mdLines.push("", "#### Shared Boundary Files Touched Upstream");
  for (const f of report.touched_boundary) mdLines.push(`- \`${f}\``);
}
if (report.touched_diverged.length > 0) {
  mdLines.push("", "#### Diverged / Fork-Owned Files Touched Upstream");
  for (const f of report.touched_diverged) mdLines.push(`- \`${f}\``);
}
if (commits.length > 0) {
  mdLines.push("", "#### Incoming Commits (up to 40)");
  for (const c of commits.slice(0, 40)) {
    mdLines.push(`- \`${c.sha}\` (${c.date}) [${c.buckets.join(", ")}] ${c.subject}`);
  }
  if (commits.length > 40) {
    mdLines.push(`- _...and ${commits.length - 40} more commit(s)_`);
  }
}

const mdText = mdLines.join("\n") + "\n";

if (jsonOut) fs.writeFileSync(jsonOut, JSON.stringify(report, null, 2) + "\n");
if (mdOut) fs.writeFileSync(mdOut, mdText);
if (ghOut) {
  const kv = [
    `upstream_url=${report.upstream_url}`,
    `upstream_ref=${report.upstream_ref}`,
    `target_branch=${report.target_branch}`,
    `upstream_sha=${report.upstream_sha}`,
    `short_sha=${report.short_sha}`,
    `behind_count=${report.behind_count}`,
    `needs_agy_triage=${report.needs_agy_triage}`,
    `rune_rev_changed=${report.rune_rev_changed}`,
  ].join("\n") + "\n";
  fs.appendFileSync(ghOut, kv);
}

if (!jsonOut && !mdOut && !ghOut) {
  process.stdout.write(mdText);
}
