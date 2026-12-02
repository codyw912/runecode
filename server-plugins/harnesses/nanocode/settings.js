import { readFile } from "node:fs/promises"
import { homedir } from "node:os"
import { join } from "node:path"

export function configured(env = process.env) {
    return Boolean(env.NANOCODE_ANTHROPIC_API_KEY || env.ANTHROPIC_API_KEY ||
        env.NANOCODE_OPENAI_API_KEY || env.OPENAI_API_KEY)
}

// Read only the user's model selection. The embedded SDK uses API-key billing.
export async function settings(env = process.env) {
    const directory = env.NANOCODE_HOME || join(homedir(), ".nanocode")
    let defaults = {}
    try {
        defaults = JSON.parse(await readFile(join(directory, "defaults.json"), "utf8"))
    } catch (error) {
        if (error.code !== "ENOENT") throw error
    }
    const claudeKey = env.NANOCODE_ANTHROPIC_API_KEY || env.ANTHROPIC_API_KEY
    const provider = env.NANOCODE_HARNESS || defaults.harness || (claudeKey ? "claude" : "codex")
    const selected = defaults.harness && defaults.harness !== provider ? {} : defaults
    const model = env.NANOCODE_MODEL || selected.model
    const thinking = selected.thinking
    if (provider === "claude") {
        if (!claudeKey) throw new Error("Set ANTHROPIC_API_KEY for the nanocode Claude harness.")
        const base = env.NANOCODE_ANTHROPIC_BASE_URL || "https://api.anthropic.com/v1"
        const endpoint = base.replace(/\/$/, "") + "/messages"
        return { provider, model, thinking, key: claudeKey, endpoint }
    }
    if (provider === "codex") {
        const key = env.NANOCODE_OPENAI_API_KEY || env.OPENAI_API_KEY
        const endpoint = env.NANOCODE_OPENAI_BASE_URL || "https://api.openai.com/v1"
        if (!key) throw new Error("Set OPENAI_API_KEY for the nanocode Codex harness.")
        return { provider, model, thinking, key, endpoint }
    }
    throw new Error("Rune's embedded nanocode supports the claude and codex harnesses.")
}

export function dispatcher(config, turnSignal) {
    const origin = new URL(config.endpoint).origin
    return (request, signal) => {
        if (new URL(request.endpoint).origin !== origin) {
            throw new Error("Nanocode requested a different model origin.")
        }
        const headers = new Headers(request.headers)
        if (config.provider === "claude") headers.set("x-api-key", config.key)
        else headers.set("authorization", "Bearer " + config.key)
        return fetch(request.endpoint, {
            method: request.method,
            headers,
            body: request.body,
            duplex: "half",
            redirect: "error",
            signal: AbortSignal.any([signal, turnSignal]),
        })
    }
}
