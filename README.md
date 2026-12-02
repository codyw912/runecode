# RuneCode

RuneCode is a native Rust desktop app for working with multiple coding agents in one project. You can start a thread with nanocode, hand it to Pi, and review both agents’ edits in the same Git diff. RuneCode owns the conversation and the approval UI. Each harness runs its own agent loop.

RuneCode reuses the window, composer, timeline and diff viewer from opencode-rune. The thread and handoff workflow follows T3 Code. The desktop launches directly and needs no OpenCode server. [opencode-rune](https://github.com/anomalyco/opencode-rune) · [T3 Code](https://github.com/pingdotgg/t3code)

## Run from source

The native app lives on the `multi-harness` branch. With Rust and Cargo installed, clone that branch and open a project:

```sh
git clone --branch multi-harness https://github.com/codyw912/runecode.git
cd runecode
cargo run --locked -p rune-agent-gui -- --project /path/to/project
```

Omit `--project` to use the current directory. Choose a harness you have configured, then send a prompt from the composer.

## Harnesses

| Harness | How RuneCode drives it | What you need |
| --- | --- | --- |
| nanocode | Embeds the Rust crate in the desktop process. RuneCode supplies project-scoped file tools and asks before writing. | Set `ANTHROPIC_API_KEY` or `OPENAI_API_KEY`. Optionally set `NANOCODE_MODEL` to a supported model. |
| Claude Code | The official Claude Agent SDK starts the installed Claude Code executable. | Install Claude Code and Node.js. From the checkout, run `npm ci --omit=optional --prefix apps/agent-gui/adapters` and configure [SDK authentication](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use). |
| Codex | Starts `codex app-server` over stdio and reconnects using the Codex thread ID. | Install and sign in to the Codex CLI. |
| Pi | Uses Pi’s RPC mode and a RuneCode extension for tool approvals. | Install and configure `pi`. |
| Oh My Pi | Uses the harness’s Agent Client Protocol (ACP) endpoint. | Install and configure `omp`. |
| fx | Uses the editor endpoint exposed by `fx acp`. | Install and configure `fx`. |
| Google Antigravity | Starts the official `agy acp` process. The CLI retains the user’s credentials and applies its workspace rules. | Install Google’s CLI and sign in with `agy acp --login`. [Google’s editor setup](https://antigravity.google/docs/ide/extensions/acp/) · [Additional terms](https://antigravity.google/terms/) |

## Working in a thread

- **Resume.** RuneCode stores the transcript and native session ID locally for each project. Reopen the project and use **Previous** or **Next** to return to a thread. An interrupted turn is marked for review.
- **Hand off.** Choose **Hand off** and a receiving harness. Your next prompt carries the visible conversation and tool history into a fresh harness session. Earlier turns stay in the same RuneCode thread. Private reasoning stays with the original harness.
- **Review.** Answer tool requests in the window. Open **Tracked changes** to inspect staged and unstaged edits to tracked files against Git, including changes made outside RuneCode.

The native host lives in `apps/agent-gui`. Its adapter decisions cover the SDK, RPC and ACP options for each harness, including the terms governing Antigravity’s editor integration. [Native host source](https://github.com/codyw912/runecode/tree/multi-harness/apps/agent-gui) · [Harness integration decisions](https://github.com/codyw912/runecode/blob/multi-harness/docs/harness-integrations.md)

## License

RuneCode carries forward opencode-rune’s MIT license. [License](LICENSE)
