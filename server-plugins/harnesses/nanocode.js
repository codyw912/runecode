import assert from "node:assert/strict"
import { readFile, realpath } from "node:fs/promises"
import { createRequire } from "node:module"
import { setTimeout as delay } from "node:timers/promises"
import { promptBlocks, transcript } from "./transcript.js"
import { dispatcher, settings } from "./nanocode/settings.js"
import { checkout, checkpoint } from "./nanocode/journal.js"
import { replyDigest } from "./continuation.js"
import { workspaceHost } from "./nanocode/workspace.js"

const require = createRequire(import.meta.url)
const turnTimeMaxMs = 30 * 60_000
const promptBytesMax = 4 * 1024 * 1024
const turnsActiveMax = 4
let turnsActive = 0
let sdk

// Compile the immutable module once. Each turn gets isolated WASM memory.
function loadSDK() {
    sdk ??= Promise.all([
        import("nanocode-ts"),
        import("nanocode-ts/node"),
        readFile(require.resolve("nanocode-ts/nanocode_wasm.wasm")).then(WebAssembly.compile),
    ]).catch((error) => {
        sdk = undefined
        throw error
    })
    return sdk
}

function output(emit, requestID) {
    const parts = transcript(emit)
    const streamed = new Set()

    function chunk(kind, text) {
        if (text) parts.update({ sessionUpdate: kind, content: { type: "text", text } })
    }
    function published(events) {
        for (const record of events) {
            if (record.request_id !== requestID || record.event.source !== "agent") continue
            const { type, payload, protocol_version } = record.event.event
            assert.equal(protocol_version, 1, "Unsupported embedded nanocode event version")
            const item = JSON.stringify([payload.model_call_index, payload.item_id])
            switch (type) {
                case "assistant.delta":
                    streamed.add(item)
                    chunk("agent_message_chunk", payload.text)
                    break
                case "assistant.message":
                    if (!streamed.delete(item)) chunk("agent_message_chunk", payload.text)
                    parts.close()
                    break
                case "reasoning.summary.delta":
                    chunk("agent_thought_chunk", payload.text)
                    break
                case "tool.call":
                    parts.update({ sessionUpdate: "tool_call", toolCallId: payload.call_id,
                        title: payload.tool, rawInput: payload.arguments })
                    break
                case "tool.result":
                    parts.update({ sessionUpdate: "tool_call_update", toolCallId: payload.call_id,
                        title: payload.tool, rawOutput: payload.result,
                        status: payload.status === "completed" ? "completed" : "failed" })
                    break
            }
        }
    }
    return {
        published,
        finish(usage = {}) {
            parts.close()
            const cacheRead = usage.cached_input_tokens ?? 0
            const cacheWrite = usage.cache_write_input_tokens ?? 0
            const reasoning = usage.reasoning_output_tokens ?? 0
            return {
                finishReason: { unified: "stop", raw: "completed" },
                usage: {
                    inputTokens: {
                        total: usage.input_tokens, cacheRead, cacheWrite,
                        noCache: usage.input_tokens === undefined ? undefined :
                            Math.max(0, usage.input_tokens - cacheRead - cacheWrite),
                    },
                    outputTokens: {
                        total: usage.output_tokens, reasoning,
                        text: usage.output_tokens === undefined ? undefined :
                            Math.max(0, usage.output_tokens - reasoning),
                    },
                },
            }
        },
    }
}

async function drive(runtime, scope, requestID, prompt, signal) {
    const submitted = await runtime.submit(scope, { request_id: requestID, prompt, metadata: {} })
    if (submitted.submitted !== "accepted") {
        throw new Error("Nanocode submit: " + submitted.submitted)
    }
    const cancel = () => { void runtime.cancel(scope, requestID, {}).catch(() => {}) }
    signal.addEventListener("abort", cancel, { once: true })
    try {
        for (;;) {
            // The turn deadline also aborts host I/O while drive is suspended.
            signal.throwIfAborted()
            const step = await runtime.drive(requestID)
            signal.throwIfAborted()
            if (step.finished) {
                const report = step.finished.report
                if (report.status === "completed") return report.ok?.usage
                const detail = report.detail ?? JSON.stringify(report.error ?? "unknown error")
                throw new Error("Nanocode turn " + report.status + ": " + detail)
            }
            if (step.waiting || step.resumed) {
                await delay(10, undefined, { signal })
                continue
            }
            throw new Error("Nanocode failed to drive the submitted turn: " + JSON.stringify(step))
        }
    } finally {
        signal.removeEventListener("abort", cancel)
    }
}

export async function nanocodeTurn(ctx, spec, options, abortSignal, emit) {
    abortSignal.throwIfAborted()
    if (turnsActive >= turnsActiveMax) throw new Error("All four nanocode runtime slots are busy.")
    assert(turnsActive >= 0)
    turnsActive++
    try {
        return await run(ctx, spec.pool, await settings(), options, abortSignal, emit)
    } finally {
        assert(turnsActive > 0 && turnsActive <= turnsActiveMax)
        turnsActive--
    }
}

async function run(ctx, pool, config, options, abortSignal, emit) {
    const signal = AbortSignal.any([abortSignal, AbortSignal.timeout(turnTimeMaxMs)])
    const headers = options.headers ?? {}
    const scope = headers["x-rune-session"] || "generate"
    const primary = headers["x-rune-kind"] === "primary" && Boolean(headers["x-rune-session"])
    const instructions = options.prompt.filter((message) => message.role === "system")
        .map(({ content }) => content).join("\n\n")
    const messages = options.prompt.filter((message) => message.role !== "system")
    if (Buffer.byteLength(JSON.stringify(options.prompt)) > promptBytesMax) {
        throw new Error("Nanocode conversation exceeds 4 MiB.")
    }
    const root = primary ? await realpath(ctx.location.directory) : undefined
    // WASM paths are POSIX on every host. The workspace callbacks map Windows paths.
    const workspace = process.platform === "win32" && primary ? "/workspace" : root
    const tools = headers["x-rune-agent"] === "plan" ? "files" : "all"
    const [{ AgentRuntime, Contracts }, { Sql }, wasm] = await loadSDK()
    const requestID = Contracts.sessionUuid()
    const cache = primary ? pool : undefined
    const sessionKey = JSON.stringify([scope, headers["x-rune-agent"], root])
    const journal = checkout(cache, sessionKey, options.prompt, config, () => ({
        sql: Sql.open("", { valueLimit: 16 * 1024 * 1024 }), sessionID: Contracts.sessionUuid(),
    }))
    const reply = replyDigest()
    const stream = output((part) => { reply.part(part); emit(part) }, requestID)
    try {
        const runtime = await AgentRuntime.instantiate(wasm, journal.sql, {
            published: stream.published,
        })
        let result
        try {
            signal.throwIfAborted()
            await runtime.open({
                scope, session_id: journal.sessionID, subscription: false,
                provider: config.provider, model: config.model, thinking: config.thinking,
                endpoint: config.endpoint, instructions, headless: true,
                max_tokens: options.maxOutputTokens || 8192,
                workspace,
                workspace_tools: primary ? tools : "none",
                claude_orchestration: "direct", codex_orchestration: "direct",
                // Deliver the final answer once. The optional finish check asks for a second one.
                skip_finish_check: true, subagents: false, code_mode: false, web_search: false,
            }, {
                dispatch: dispatcher(config, signal),
                workspace: primary ? workspaceHost(ctx, headers, signal, root) : undefined,
            })
            const input = journal.resumed ? messages.slice(-1) : messages
            const prompt = promptBlocks(input)[0].text
            const usage = await drive(runtime, scope, requestID, prompt, signal)
            result = stream.finish(usage)
        } finally {
            await runtime.dispose()
        }
        if (cache) checkpoint(cache, sessionKey, journal, options.prompt, reply)
        else journal.sql.close()
        return result
    } catch (error) {
        journal.sql.close()
        throw error
    }
}
