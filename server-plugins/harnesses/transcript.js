// ACP takes user content blocks. Replay the visible history for fresh sessions,
// including forks and rewinds. Leave a single user prompt unchanged.
export function promptBlocks(prompt) {
  const messages = prompt.map(({ role, content }) => {
    if (typeof content === "string") return { role, text: content }
    const parts = content.map((part) => {
      if (part.type === "text") return part.text
      if (part.type === "reasoning") return ""
      if (part.type === "tool-call") return JSON.stringify({ tool: part.toolName, input: part.input })
      if (part.type === "tool-result") return JSON.stringify({ tool: part.toolName, output: part.output })
      throw new Error("Unsupported prompt part for a text harness: " + part.type)
    })
    return { role, text: parts.filter(Boolean).join("\n") }
  }).filter((message) => message.text)
  const text = messages.length === 1 && messages[0].role === "user" ? messages[0].text :
    messages.map((message) => message.role + ":\n" + message.text).join("\n\n")
  return [{ type: "text", text }]
}

export function transcript(emit) {
  let block = { kind: "closed" }
  let nextID = 0
  const tools = new Map()

  function close() {
    if (block.kind === "closed") return
    emit({ type: block.kind + "-end", id: block.id })
    block = { kind: "closed" }
  }

  function update(event) {
    switch (event.sessionUpdate) {
      case "agent_message_chunk":
      case "agent_thought_chunk": {
        if (event.content.type !== "text") return
        const kind = event.sessionUpdate === "agent_message_chunk" ? "text" : "reasoning"
        if (block.kind !== kind) {
          close()
          block = { kind, id: String(++nextID) }
          emit({ type: kind + "-start", id: block.id })
        }
        emit({ type: kind + "-delta", id: block.id, delta: event.content.text })
        break
      }
      case "tool_call":
      case "tool_call_update": {
        close()
        const id = event.toolCallId
        let call = tools.get(id)
        if (!call) {
          call = { name: event.title || event.kind || "tool", content: [] }
          tools.set(id, call)
          emit({ type: "tool-call", toolCallId: id, toolName: call.name,
            input: JSON.stringify(event.rawInput ?? {}), providerExecuted: true })
        }
        if (event.content) call.content = event.content
        if (event.status === "completed" || event.status === "failed") {
          emit({ type: "tool-result", toolCallId: id, toolName: call.name,
            result: event.rawOutput ?? call.content, isError: event.status === "failed" })
          tools.delete(id)
        }
        break
      }
    }
  }
  return { update, close }
}
