import which from "which"
import { antigravityTurns } from "./antigravity.js"
import { languageModel } from "./session.js"
import { nanocodeTurn } from "./nanocode.js"
import { journals } from "./nanocode/journal.js"
import { configured } from "./nanocode/settings.js"

const programs = [
  ["pi", "Pi", "pi-acp", []],
  ["omp", "Oh My Pi", "omp", ["acp"]],
  ["fx", "Vercel fx", "fx", ["acp"]],
]

export default {
  id: "rune.provider.harnesses",
  async setup(ctx) {
    const pool = journals()
    const available = []
    for (const [id, name, program, args] of programs) {
      const command = await which(program, { nothrow: true })
      if (command) available.push({ id, name, command, args, action: id + ".permission" })
    }
    // The server operator enables this entry for one OS user with their own agy account.
    if (process.env.RUNE_ANTIGRAVITY === "1") {
      const command = await which("agy", { nothrow: true })
      if (command) available.push({
        id: "antigravity", name: "Google Antigravity", command, args: ["acp"],
        action: "antigravity.permission", runTurn: antigravityTurns(),
      })
    }
    if (configured()) {
      available.push({ id: "nanocode", name: "nanocode", pool, runTurn: nanocodeTurn })
      await ctx.permission.hook("evaluate", (event) => {
        if (event.action === "shell" && event.metadata?.nanocode && event.effect === "allow") {
          event.effect = "ask"
        }
      })
    }
    for (const spec of available) {
      const { id, name, action } = spec
      const scope = { providerID: id }
      await ctx.provider.transform((editor) => editor.add({
        info: { id, name, activation: "enabled", package: "aisdk:rune-" + id },
        models: [{
          id: "default", modelID: "default", providerID: id, name: name + " (configured model)",
          capabilities: { tools: false, input: ["text"], output: ["text"] },
          variants: [], time: { released: 0 }, cost: [], status: "active", enabled: true,
          limit: { context: 0, output: 0 },
        }],
      }))
      if (action) await ctx.permission.hook("evaluate", (event) => {
        if (event.action === action && event.effect === "allow") event.effect = "ask"
      })
      await ctx.session.hook("model.request", (event) => {
        event.headers["x-rune-session"] = event.sessionID
        event.headers["x-rune-kind"] = event.kind
        event.headers["x-rune-agent"] = event.agent
      }, scope)
      await ctx.session.hook("retry", (event) => { event.decision = { retry: false } }, scope)
      await ctx.aisdk.hook("sdk", (event) => {
        event.sdk = { languageModel: () => languageModel(ctx, spec, spec.runTurn) }
      }, scope)
    }
    return () => pool.close()
  },
}
