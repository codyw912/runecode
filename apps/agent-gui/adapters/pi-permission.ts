import type { ExtensionAPI } from "@earendil-works/pi-coding-agent"

export default function runePermissions(pi: ExtensionAPI) {
  pi.on("tool_call", async (call, ctx) => {
    const allowed = ctx.hasUI && await ctx.ui.confirm(call.toolName, JSON.stringify(call.input))
    if (!allowed) return { block: true, reason: "User declined the tool call" }
  })
}
