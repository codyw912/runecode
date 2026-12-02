import { follows, promptDigest, replyDigest } from "./continuation.js"
import { acpTurn } from "./session.js"
import { promptBlocks } from "./transcript.js"

// An idle binding can be consumed once. Failed or cancelled turns may have changed the
// CLI journal. Only a completed turn can put its session back into the map.
export function antigravityTurns() {
    const idle = new Map()
    const idleMax = 64

    return async (ctx, spec, options, signal, emit) => {
        const headers = options.headers ?? {}
        const key = headers["x-rune-session"]
        if (!key || headers["x-rune-kind"] !== "primary" || options.prompt.at(-1)?.role !== "user") {
            throw new Error("Antigravity accepts user turns in an OpenCode conversation.")
        }
        if (headers["x-rune-agent"] === "plan") {
            throw new Error("Antigravity's Plan mode cannot enforce a read-only workspace.")
        }

        // Google owns the instructions, tools, credentials and loop. Rune supplies user
        // input and visible history when a conversation starts on a different branch.
        const messages = options.prompt.filter((message) => message.role !== "system")
        const entry = idle.get(key)
        idle.delete(key)
        const resume = entry && follows(entry, messages) ? entry.sessionID : undefined
        const prompt = promptBlocks(resume ? messages.slice(-1) : messages)
        const reply = replyDigest()
        let sessionID
        try {
            const result = await acpTurn(ctx, spec, options, signal, (part) => {
                reply.part(part)
                emit(part)
            }, { resume, prompt, opened: (id) => { sessionID = id } })
            signal.throwIfAborted()
            if (idle.size >= idleMax && !idle.has(key)) idle.delete(idle.keys().next().value)
            idle.set(key, { sessionID, input: promptDigest(messages), reply: reply.finish() })
            return result
        } catch (error) {
            if (error.code === -32000 || /authentication required/i.test(error.message)) {
                throw new Error("Sign in with agy acp --login on the workspace server.", { cause: error })
            }
            throw error
        }
    }
}
