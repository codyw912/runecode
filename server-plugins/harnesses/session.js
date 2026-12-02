import { Readable, Writable } from "node:stream"
import { ClientSideConnection, ndJsonStream } from "@agentclientprotocol/sdk"
import spawn from "cross-spawn"
import { promptBlocks, transcript } from "./transcript.js"

function permission(ctx, spec, headers, signal) {
  return async ({ options, toolCall }) => {
    const cancelled = { outcome: { outcome: "cancelled" } }
    const choices = options.filter((item) => item.kind === "allow_once")
    // A confirm dialog cannot express a choice between several different actions.
    const once = choices.length === 1 ? choices[0] : undefined
    if (!once || signal.aborted || !headers["x-rune-session"]) return cancelled
    try {
      await ctx.permission.assert({
        sessionID: headers["x-rune-session"], agent: headers["x-rune-agent"],
        action: spec.action, resources: [toolCall.title || toolCall.toolCallId],
        metadata: { input: toolCall.rawInput ?? {}, locations: toolCall.locations ?? [] },
      })
      if (!signal.aborted) return { outcome: { outcome: "selected", optionId: once.optionId } }
    } catch {
      // Rejection in the native session cancels this one harness request.
    }
    return cancelled
  }
}

async function openSession(rpc, spec, cwd, resume) {
  const hello = await rpc.initialize({
    protocolVersion: 1, clientCapabilities: {},
    clientInfo: { name: "opencode-rune", title: "OpenCode Rune", version: "0.1.0" },
  })
  if (hello.protocolVersion !== 1) throw new Error(spec.name + " requires an unsupported ACP version")
  const params = { cwd, mcpServers: [] }
  if (resume) {
    const sessionId = resume
    let session
    if (hello.agentCapabilities?.sessionCapabilities?.resume) {
      session = await rpc.resumeSession({ ...params, sessionId })
    } else if (hello.agentCapabilities?.loadSession) {
      // Ignore historical updates from load until the new turn owns this ID.
      session = await rpc.loadSession({ ...params, sessionId })
    } else {
      throw new Error(spec.name + " cannot reopen the previous session.")
    }
    return { session, sessionID: sessionId }
  }
  const session = await rpc.newSession(params)
  return { session, sessionID: session.sessionId }
}

export async function acpTurn(ctx, spec, options, signal, emit, conversation) {
  signal.throwIfAborted()
  const headers = options.headers ?? {}
  const prompt = conversation?.prompt ?? promptBlocks(options.prompt)
  const cwd = ctx.location.directory
  const group = process.platform !== "win32"
  const child = spawn(spec.command, spec.args, { cwd, stdio: ["pipe", "pipe", "pipe"], windowsHide: true, detached: group })
  function stop(how) {
    if (!child.pid || child.exitCode !== null || child.signalCode) return
    try {
      if (group) process.kill(-child.pid, how)
      else child.kill(how)
    } catch (error) {
      if (error.code !== "ESRCH") throw error
    }
  }
  let diagnostic = ""
  child.stderr.setEncoding("utf8").on("data", (chunk) => { diagnostic = (diagnostic + chunk).slice(-2048) })
  const exited = new Promise((_, reject) => {
    child.once("error", reject)
    child.once("exit", (code, reason) => reject(new Error(spec.name + " exited (" + (reason ?? code) + "). " + diagnostic.trim())))
  })
  const parts = transcript(emit)
  let sessionID
  const approve = permission(ctx, spec, headers, signal)
  const rpc = new ClientSideConnection(() => ({
    sessionUpdate: async ({ sessionId, update }) => {
      if (!signal.aborted && sessionId === sessionID) parts.update(update)
    },
    requestPermission: (request) => request.sessionId === sessionID
      ? approve(request) : { outcome: { outcome: "cancelled" } },
  }), ndJsonStream(Writable.toWeb(child.stdin), Readable.toWeb(child.stdout)))
  let interrupt
  const interrupted = new Promise((_, reject) => { interrupt = reject })
  const abort = () => {
    if (sessionID) void rpc.cancel({ sessionId: sessionID }).catch(() => {})
    interrupt(signal.reason ?? new Error("Turn cancelled"))
  }
  signal.addEventListener("abort", abort, { once: true })
  let startupTimer
  const startupDeadline = new Promise((_, reject) => {
    startupTimer = setTimeout(() => reject(new Error(spec.name + " did not open an ACP session within 45 seconds")), 45000)
  })
  async function run() {
    const opened = await openSession(rpc, spec, cwd, conversation?.resume)
    const { session } = opened
    sessionID = opened.sessionID
    signal.throwIfAborted()
    conversation?.opened(sessionID)
    clearTimeout(startupTimer)
    if (headers["x-rune-kind"] !== "primary" || headers["x-rune-agent"] === "plan") {
      const mode = session.modes?.availableModes.find(({ id }) => ["plan", "read-only", "readonly"].includes(id))
      if (!mode) throw new Error(spec.name + " does not advertise a read-only mode for this request.")
      await rpc.setSessionMode({ sessionId: sessionID, modeId: mode.id })
    }
    const { stopReason, usage } = await rpc.prompt({ sessionId: sessionID, prompt })
    signal.throwIfAborted()
    parts.close()
    const reason = { end_turn: "stop", max_tokens: "length", max_turn_requests: "length", refusal: "content-filter" }[stopReason]
    if (stopReason === "cancelled") throw new Error(spec.name + " cancelled the turn.")
    return {
      finishReason: { unified: reason ?? "other", raw: stopReason },
      usage: {
        inputTokens: {
          total: usage?.inputTokens,
          noCache: usage ? Math.max(0, usage.inputTokens - (usage.cachedReadTokens ?? 0) - (usage.cachedWriteTokens ?? 0)) : undefined,
          cacheRead: usage?.cachedReadTokens,
          cacheWrite: usage?.cachedWriteTokens,
        },
        outputTokens: {
          total: usage?.outputTokens,
          text: usage ? Math.max(0, usage.outputTokens - (usage.thoughtTokens ?? 0)) : undefined,
          reasoning: usage?.thoughtTokens,
        },
      },
    }
  }
  try {
    return await Promise.race([run(), exited, interrupted, startupDeadline])
  } catch (error) {
    if (typeof error.data?.details === "string") throw new Error(error.data.details, { cause: error })
    if (error.message === "ACP connection closed" && diagnostic.trim()) {
      throw new Error(spec.name + " closed the connection. " + diagnostic.trim(), { cause: error })
    }
    throw error
  } finally {
    clearTimeout(startupTimer)
    signal.removeEventListener("abort", abort)
    // cancel() and the final prompt response may still be in flight when the UI stops.
    // Give the official runtime a bounded interval to flush its journal and exit on EOF.
    child.stdin.end()
    if (!conversation) stop("SIGTERM")
    const kill = setTimeout(() => { if (child.exitCode === null && !child.signalCode) stop("SIGKILL") }, 1500)
    kill.unref()
  }
}

export function languageModel(ctx, spec, runTurn = acpTurn) {
  return {
    specificationVersion: "v3", provider: spec.id, modelId: "default", supportedUrls: {},
    async doStream(options) {
      const cancel = new AbortController()
      const signal = options.abortSignal ? AbortSignal.any([cancel.signal, options.abortSignal]) : cancel.signal
      const stream = new ReadableStream({
        async start(controller) {
          const emit = (part) => { if (!cancel.signal.aborted) controller.enqueue(part) }
          emit({ type: "stream-start", warnings: [] })
          try {
            emit({ type: "finish", ...await runTurn(ctx, spec, options, signal, emit) })
          } catch (error) {
            emit({ type: "error", error })
          } finally {
            if (!cancel.signal.aborted) controller.close()
          }
        },
        cancel: () => cancel.abort(),
      })
      return { stream }
    },
    async doGenerate(options) {
      const content = []
      const segments = new Map()
      const result = await runTurn(ctx, spec, options, options.abortSignal ?? new AbortController().signal, (part) => {
        if (part.type === "tool-call" || part.type === "tool-result") content.push(part)
        if (part.type.endsWith("-start")) {
          const item = { type: part.type.split("-")[0], text: "" }
          content.push(item)
          segments.set(part.id, item)
        }
        if (part.type.endsWith("-delta")) segments.get(part.id).text += part.delta
      })
      return { ...result, content, warnings: [] }
    },
  }
}
