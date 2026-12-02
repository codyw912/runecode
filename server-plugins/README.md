# Archived OpenCode server plugin prototype

Choose a harness from the composer’s model picker. Messages, streamed responses, and follow-up turns use the normal Rune conversation. OpenCode runs the harness on the machine that hosts the project.

**Claude Code.** Install the official Claude Code executable on the server’s PATH. The adapter starts it through the Claude Agent SDK in the project directory. Claude Code runs its built-in tools and loads user, project, and local settings, including project instructions. When Claude Code requests tool approval, Rune presents the request in the session. Each turn receives the visible OpenCode conversation and starts a fresh Claude invocation.

Configure authentication on the server. Anthropic recommends a user-owned API key or supported cloud provider for Agent SDK integrations. Rune leaves authentication to Claude Code. [Anthropic’s authentication and credential guidance](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use)

**Codex.** Install Codex CLI on the server’s PATH and sign in with `codex login`. Codex receives the project directory and conversation history through its app-server protocol. It starts in a read-only sandbox and sends command and file-change approval requests through the session’s OpenCode permission rules.

**Pi, Oh My Pi, fx, nanocode, and Google Antigravity.** The `server-plugins/harnesses` plugin adds one entry per available harness. Install Node 22 or newer for Pi’s adapter.

| Picker entry | Required on the workspace server |
| --- | --- |
| Pi (`pi/default`) | Install `@earendil-works/pi-coding-agent` and `pi-acp`. Put both executables on PATH and configure Pi. [Pi ACP setup](https://github.com/svkozak/pi-acp) |
| Oh My Pi (`omp/default`) | Install and configure `omp` with its `acp` subcommand. [Oh My Pi](https://github.com/can1357/oh-my-pi) |
| Vercel fx (`fx/default`) | Install Vercel’s `fx` with its `acp` subcommand and configure its account. [fx ACP setup](https://fx.sh/docs/using-fx/acp) |
| nanocode (`nanocode/default`) | Set `ANTHROPIC_API_KEY` for Claude or `OPENAI_API_KEY` for Codex on the server. The plugin includes nanocode’s Rust SDK compiled to WebAssembly. [nanocode SDK](https://github.com/nanocodexyz/nanocode-ts) |
| Google Antigravity (`antigravity/default`) | Install Google's official `agy` CLI on PATH. For a workspace server dedicated to one user, sign in with `agy acp --login`, set `RUNE_ANTIGRAVITY=1` in the server environment, and restart it. [Google’s editor setup](https://antigravity.google/docs/ide/extensions/acp/) |

Send text in the Rune composer. Pi, OMP and fx start a fresh harness session with the visible conversation and send replies, tool activity and permission requests through Agent Client Protocol (ACP). Plan and background requests require a harness-advertised read-only mode.

**Embedded nanocode.** Select `nanocode/default`. The workspace server loads the SDK in process, sends model requests using the selected provider’s API key, and streams text, reasoning, tool calls, results and token usage to the conversation. OpenCode keeps the transcript. A follow-up reopens the native SQLite journal when the visible conversation matches. Rune retains the four most recently used idle journals on the server. After a restart, eviction, fork or rewind, it rebuilds context from the visible OpenCode history.

Set `NANOCODE_HARNESS` to `claude` or `codex` and `NANOCODE_MODEL` to override the saved selection in `$NANOCODE_HOME/defaults.json` (by default `~/.nanocode/defaults.json`). With no saved selection, the plugin uses Claude when its key is available and Codex otherwise. Compatible model servers can be selected with `NANOCODE_ANTHROPIC_BASE_URL` or `NANOCODE_OPENAI_BASE_URL` (include the API version, for example `http://localhost:8080/v1`).

Nanocode’s file and shell tools run through OpenCode’s permission rules. Shell approval shows the command and working directory. Plan mode permits file reads. Background turns have no workspace tools. Cancelling the turn cancels the runtime and its model requests.

**Antigravity.** Use the picker for a text conversation. Google’s CLI owns sign-in, model selection, instructions, tools and their execution. Rune sends user turns over ACP and displays approvals the CLI requests. Antigravity’s saved permission rules can allow actions without a Rune prompt. OpenCode Plan and background generation are unavailable for this entry. Google limits third-party model availability to specified editors. Rune identifies itself as OpenCode Rune. [Google’s ACP guide](https://antigravity.google/docs/ide/extensions/acp/)

A matching follow-up resumes the native conversation. Rune keeps up to 64 completed session bindings per plugin instance. After a fork, rewind, eviction, interrupted turn or server restart, Rune opens a fresh Antigravity session with the visible text and tool history. Enable this integration only where each user has their own CLI identity. Google permits third-party UIs over ACP and prohibits pooling individual entitlements. [Antigravity terms](https://antigravity.google/terms/)

The integration review compares the SDK, RPC, ACP and headless choices for each harness. [Harness integration decisions](../docs/harness-integrations.md)

Install the adapters you want from this checkout:

```sh
npm ci --prefix server-plugins/claude --omit=optional
npm ci --prefix server-plugins/codex --omit=optional
npm ci --prefix server-plugins/harnesses
```

Add their absolute paths to the existing `plugins` array in the server’s `opencode.json(c)`:

```json
{
  "plugins": [
    "/path/to/opencode-rune/server-plugins/claude",
    "/path/to/opencode-rune/server-plugins/codex",
    "/path/to/opencode-rune/server-plugins/harnesses"
  ]
}
```

Reload the server and select the installed harness in Rune’s composer. The server’s `opencode models` command lists available entries. The adapters target the OpenCode 2.4.3 server plugin API.
