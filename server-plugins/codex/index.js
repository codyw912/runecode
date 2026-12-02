import { createCodexAppServer } from "ai-sdk-provider-codex-cli"

const providerID = "codex-agent"
const scope = { providerID }

// OpenCode owns the transcript. Rebuild each turn from its prompt so forks,
// compaction and switching providers use the history visible in the composer.
function languageModel(ctx, sdk, modelID) {
  function run(method, options) {
    const headers = options.headers ?? {}
    const primary = headers["x-rune-codex-kind"] === "primary"
    const sessionID = headers["x-rune-codex-session"]
    const agent = headers["x-rune-codex-agent"]

    async function approve(action, resource, params) {
      if (!primary || !sessionID || !resource || options.abortSignal?.aborted) return { decision: "decline" }
      try {
        await ctx.permission.assert({ sessionID, agent, action, resources: [resource], metadata: { ...params } })
        return { decision: options.abortSignal?.aborted ? "cancel" : "accept" }
      } catch {
        return { decision: "decline" }
      }
    }

    const model = sdk.languageModel(modelID, {
      threadMode: "stateless",
      sandboxPolicy: "read-only",
      approvalPolicy: primary ? "untrusted" : "never",
      autoApprove: false,
      serverRequests: {
        onCommandExecutionApproval: ({ params }) => approve("bash", params.command, params),
        onFileChangeApproval: ({ params }) => approve("edit", params.grantRoot ?? ctx.location.directory, params),
      },
    })
    return model[method]({ ...options, providerOptions: {}, headers: {} })
  }

  return {
    specificationVersion: "v3",
    provider: providerID,
    modelId: modelID,
    supportedUrls: {},
    doStream: (options) => run("doStream", options),
    doGenerate: (options) => run("doGenerate", options),
  }
}

export default {
  id: "rune.provider.codex",
  async setup(ctx) {
    const sdk = createCodexAppServer({
      defaultSettings: { codexPath: "codex", cwd: ctx.location.directory, logger: false },
    })
    try {
      const { models } = await sdk.listModels()
      await ctx.provider.transform((editor) => {
        editor.add({
          info: { id: providerID, name: "Codex", activation: "enabled", package: "aisdk:rune-codex" },
          models: models.map((model) => ({
            id: model.id, modelID: model.id, providerID, name: model.name ?? model.displayName ?? model.id,
            capabilities: { tools: false, input: ["text", "image"], output: ["text"] },
            variants: [], time: { released: 0 }, cost: [], status: "active", enabled: true,
            limit: { context: model.contextWindow ?? 0, output: 0 },
          })),
        })
      })
      await ctx.session.hook("model.request", (event) => {
        event.headers["x-rune-codex-kind"] = event.kind
        event.headers["x-rune-codex-session"] = event.sessionID
        event.headers["x-rune-codex-agent"] = event.agent
      }, scope)
      await ctx.session.hook("retry", (event) => {
        event.decision = { retry: false }
      }, scope)
      await ctx.aisdk.hook("sdk", (event) => {
        event.sdk = { languageModel: (id) => languageModel(ctx, sdk, id) }
      }, scope)
    } catch (error) {
      await sdk.close()
      throw error
    }
    return () => sdk.close()
  },
}
