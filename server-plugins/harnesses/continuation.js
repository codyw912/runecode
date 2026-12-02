import { createHash } from "node:crypto"

export const promptDigest = (value) => createHash("sha256").update(JSON.stringify(value)).digest("hex")

// Project the parts OpenCode stores. Feed text deltas directly into a hash so an idle
// session binding retains only a fingerprint of the visible response.
export function replyDigest() {
    const hash = createHash("sha256")
    let text
    const add = (fields) => hash.update(JSON.stringify(fields) + "\n")
    return {
        part(part) {
            switch (part.type) {
                case "text-start":
                    text = createHash("sha256")
                    break
                case "text-delta":
                    text.update(part.delta)
                    break
                case "text-end":
                    add(["text", text.digest("hex")])
                    text = undefined
                    break
                case "tool-call":
                    add(["call", part.toolCallId, part.toolName, JSON.parse(part.input)])
                    break
                case "tool-result": {
                    const value = typeof part.result === "string" ?
                        part.result : JSON.stringify(part.result)
                    add(["result", part.toolCallId, part.toolName, part.isError === true, value])
                    break
                }
            }
        },
        stored(part) {
            switch (part.type) {
                case "reasoning":
                    break
                case "text":
                    add(["text", createHash("sha256").update(part.text).digest("hex")])
                    break
                case "tool-call":
                    add(["call", part.toolCallId, part.toolName, part.input])
                    break
                case "tool-result":
                    add(["result", part.toolCallId, part.toolName,
                        part.output?.type?.startsWith("error-") ?? false, part.output?.value])
                    break
                default:
                    add(["unsupported", part.type])
            }
        },
        finish: () => hash.digest("hex"),
    }
}

export function follows(entry, prompt) {
    if (prompt.at(-1)?.role !== "user") return false
    const past = prompt.slice(0, -1)
    const end = past.findLastIndex((message) => message.role === "user") + 1
    if (!end || end === past.length || promptDigest(past.slice(0, end)) !== entry.input) return false
    const reply = replyDigest()
    for (const { role, content } of past.slice(end)) {
        if (role !== "assistant" && role !== "tool") return false
        if (typeof content === "string") reply.stored({ type: "text", text: content })
        else for (const part of content) reply.stored(part)
    }
    return reply.finish() === entry.reply
}
