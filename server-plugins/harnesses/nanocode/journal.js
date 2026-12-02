import { follows, promptDigest } from "../continuation.js"

// A journal is either owned by a running turn or held here for its exact successor.
// OpenCode owns persisted conversations. Closing an idle journal drops its temporary database.
const journalsIdleMax = 4

export function journals() {
    const idle = new Map()
    let phase = "open"
    return {
        take(scope) {
            const entry = idle.get(scope)
            idle.delete(scope)
            return entry
        },
        keep(scope, entry) {
            if (phase === "closed") return entry.sql.close()
            const previous = idle.get(scope)
            previous?.sql.close()
            idle.delete(scope)
            if (idle.size === journalsIdleMax) {
                const oldest = idle.keys().next().value
                idle.get(oldest).sql.close()
                idle.delete(oldest)
            }
            idle.set(scope, entry)
        },
        close() {
            phase = "closed"
            for (const entry of idle.values()) entry.sql.close()
            idle.clear()
        },
    }
}

export function checkout(pool, scope, prompt, config, create) {
    const configKey = promptDigest([config.provider, config.model, config.thinking, config.endpoint])
    const entry = pool?.take(scope)
    if (entry && entry.configKey === configKey && follows(entry, prompt)) {
        return { ...entry, resumed: true }
    }
    entry?.sql.close()
    return { ...create(), configKey, resumed: false }
}

export function checkpoint(pool, scope, journal, prompt, reply) {
    pool.keep(scope, {
        sql: journal.sql, sessionID: journal.sessionID, configKey: journal.configKey,
        input: promptDigest(prompt), reply: reply.finish(),
    })
}
