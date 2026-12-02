import { query } from "@anthropic-ai/claude-agent-sdk"
import { access, stat } from "node:fs/promises"
import { constants } from "node:fs"
import { delimiter, isAbsolute, join } from "node:path"
import { createInterface } from "node:readline"

const write = (event) => process.stdout.write(JSON.stringify(event) + "\n")
const pending = new Map()
let sequence = 0
let session = process.argv[2]
let active

async function ask(tool, input, { signal }) {
  const id = ++sequence
  const deny = { behavior: "deny", message: "User declined" }
  if (signal.aborted) return deny
  return new Promise((resolve) => {
    const finish = (accepted) => {
      signal.removeEventListener("abort", abort)
      pending.delete(id)
      resolve(accepted ? { behavior: "allow", updatedInput: input } : deny)
    }
    const abort = () => finish(false)
    signal.addEventListener("abort", abort, { once: true })
    pending.set(id, finish)
    write({ type: "approval", id, title: tool + "\n" + JSON.stringify(input) })
  })
}

async function claudeExecutable() {
  const name = process.platform === "win32" ? "claude.exe" : "claude"
  for (const directory of (process.env.PATH ?? "").split(delimiter).filter(isAbsolute)) {
    const candidate = join(directory, name)
    try {
      await access(candidate, constants.X_OK)
      if ((await stat(candidate)).isFile()) return candidate
    } catch (error) {
      if (!["ENOENT", "ENOTDIR", "EACCES"].includes(error.code)) throw error
    }
  }
  throw Error("Install Claude Code and make its executable available on PATH")
}

async function turn(prompt, abortController) {
  const options = { cwd: process.cwd(), abortController, resume: session,
    settingSources: ["user", "project", "local"], permissionMode: "default",
    includePartialMessages: true, canUseTool: ask, pathToClaudeCodeExecutable: await claudeExecutable() }
  let streamed = false
  let completed = false
  for await (const event of query({ prompt, options })) {
    if (event.session_id && session !== event.session_id) { session = event.session_id; write({ type: "bound", id: session }) }
    if (event.type === "stream_event") {
      const delta = event.event.delta
      if (delta?.type === "text_delta") { streamed = true; write({ type: "text", text: delta.text }) }
    }
    if (event.type === "assistant") {
      for (const block of event.message.content) {
        if (block.type === "tool_use") write({ type: "tool", id: block.id, name: block.name, input: block.input })
      }
    }
    if (event.type === "user" && Array.isArray(event.message?.content)) {
      for (const block of event.message.content) {
        if (block.type === "tool_result") write({ type: "tool_result", id: block.tool_use_id, output: block.content, failed: block.is_error })
      }
    }
    if (event.type === "result") {
      if (event.is_error || event.subtype !== "success") throw Error(event.errors?.join("\n") || event.result || event.subtype)
      if (!streamed && event.result) write({ type: "text", text: event.result })
      completed = true
    }
  }
  if (!completed) throw Error("Claude Code ended before returning a result")
}

const lines = createInterface({ input: process.stdin, crlfDelay: Infinity })
lines.on("line", (line) => {
  const message = JSON.parse(line)
  if (message.type === "prompt" && !active) {
    active = new AbortController()
    turn(message.message, active)
      .then(() => write({ type: "done" }), (error) => write({ type: "error", message: String(error) }))
      .finally(() => { for (const answer of pending.values()) answer(false); active = undefined })
  } else if (message.type === "answer") pending.get(message.id)?.(message.option === "allow")
  else if (message.type === "abort") active?.abort()
})
lines.on("close", () => active?.abort())
