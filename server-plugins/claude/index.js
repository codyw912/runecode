import { createClaudeCode } from "ai-sdk-provider-claude-code"
import which from "which"

const providerID = "claude-code"
const scope = { providerID }
const models = { sonnet: "Sonnet", opus: "Opus", haiku: "Haiku" }

// The CLI has already evaluated its own rules when it calls canUseTool.
const permissionAction = "claude-code.tool"

function languageModel(ctx, executable, id) {
  function run(method, options) {
    const headers = options.headers ?? {}
    const sessionID = headers["x-rune-claude-session"]
    const agent = headers["x-rune-claude-agent"]
    const primary = headers["x-rune-claude-kind"] === "primary" && Boolean(sessionID)
    const denied = { behavior: "deny", message: "Permission was not granted." }

    async function canUseTool(name, input, { signal }) {
      if (!primary || signal.aborted || options.abortSignal?.aborted) return denied
      const resource = input.command ?? input.file_path ?? input.path ?? input.url
      const description = typeof resource === "string" ? name + ": " + resource : name
      try {
        await ctx.permission.assert({
          sessionID, agent, action: permissionAction,
          resources: [description], metadata: { tool: name, input },
        })
        if (signal.aborted || options.abortSignal?.aborted) return denied
        return { behavior: "allow", updatedInput: input }
      } catch {
        return denied
      }
    }

    const sdk = createClaudeCode({
      defaultSettings: {
        pathToClaudeCodeExecutable: executable,
        cwd: ctx.location.directory,
        systemPrompt: { type: "preset", preset: "claude_code" },
        settingSources: primary ? ["user", "project", "local"] : [],
        tools: primary ? { type: "preset", preset: "claude_code" } : [],
        strictMcpConfig: !primary,
        permissionMode: primary && agent === "plan" ? "plan" : "default",
        permissionPrompts: "host",
        canUseTool,
        streamingInput: "always",
        logger: false,
      },
    })
    // Each invocation receives the visible conversation. This also works after a
    // fork, a rewind or a turn from another provider, without reusing stale CLI state.
    return sdk.languageModel(id)[method]({ ...options, tools: [], providerOptions: {}, headers: {} })
  }
  return {
    specificationVersion: "v3", modelId: id, provider: providerID, supportedUrls: {},
    doGenerate: (options) => run("doGenerate", options),
    doStream: (options) => run("doStream", options),
  }
}

export default {
  id: "rune.provider.claude-code",
  async setup(ctx) {
    const executable = await which("claude", { nothrow: true })
    if (!executable) return
    await ctx.provider.transform((editor) => {
      editor.add({
        info: { id: providerID, name: "Claude Code", activation: "enabled", package: "aisdk:rune-claude" },
        models: Object.entries(models).map(([id, name]) => ({
          id, modelID: id, providerID, name,
          capabilities: { tools: false, input: ["text", "image"], output: ["text"] },
          variants: [], time: { released: 0 }, cost: [], status: "active", enabled: true,
          limit: { context: 0, output: 0 },
        })),
      })
    })
    await ctx.permission.hook("evaluate", (event) => {
      if (event.action === permissionAction && event.effect === "allow") event.effect = "ask"
    })
    await ctx.session.hook("model.request", (event) => {
      event.headers["x-rune-claude-session"] = event.sessionID
      event.headers["x-rune-claude-agent"] = event.agent
      event.headers["x-rune-claude-kind"] = event.kind
    }, scope)
    await ctx.session.hook("retry", (event) => {
      event.decision = { retry: false }
    }, scope)
    await ctx.aisdk.hook("sdk", (event) => {
      event.sdk = { languageModel: (id) => languageModel(ctx, executable, id) }
    }, scope)
  },
}
