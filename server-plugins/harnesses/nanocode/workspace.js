import { lstat, mkdir, open, realpath, rename, unlink } from "node:fs/promises"
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path"
import { randomUUID } from "node:crypto"
import { constants } from "node:fs"
import { spawn } from "node:child_process"

const fileBytesMax = 4 * 1024 * 1024
const commandBytesMax = 1024 * 1024
const commandTimeMaxMs = 120_000

// Bound the read itself. A stat check followed by readFile can race a growing file.
async function readBytes(path) {
    let file
    try {
        const flags = constants.O_RDONLY | (constants.O_NONBLOCK ?? 0) | (constants.O_NOFOLLOW ?? 0)
        file = await open(path, flags)
        const stat = await file.stat()
        if (!stat.isFile()) throw new Error("Nanocode can read regular files only.")
        const size = stat.size
        if (size > fileBytesMax) throw new Error("Nanocode file exceeds 4 MiB.")
        const bytes = Buffer.alloc(size + 1)
        let offset = 0
        while (offset < bytes.length) {
            const { bytesRead } = await file.read(bytes, offset, bytes.length - offset)
            if (!bytesRead) return bytes.subarray(0, offset)
            offset += bytesRead
        }
        throw new Error("File grew during the read. Read it again.")
    } catch (error) {
        if (error.code === "ENOENT") return null
        throw error
    } finally {
        await file?.close()
    }
}

function commandRun(request, signal) {
    signal.throwIfAborted()
    const grouped = process.platform !== "win32"
    const child = spawn(request.command, {
        cwd: request.cwd, shell: true, detached: grouped, windowsHide: true, stdio: "pipe",
    })
    const stdout = [], stderr = []
    let bytes = 0
    let truncated = false
    const collect = (chunks) => (chunk) => {
        const take = Math.min(chunk.length, commandBytesMax - bytes)
        if (take) chunks.push(chunk.subarray(0, take))
        bytes += take
        if (take < chunk.length) truncated = true
    }
    child.stdout.on("data", collect(stdout))
    child.stderr.on("data", collect(stderr))
    const stop = () => {
        if (!child.pid) return
        try {
            if (grouped) process.kill(-child.pid, "SIGKILL")
            else {
                // cmd.exe can leave a grandchild holding the output pipe after it exits.
                const system = process.env.SystemRoot || "C:\\Windows"
                const taskkill = join(system, "System32", "taskkill.exe")
                const killer = spawn(taskkill, ["/pid", String(child.pid), "/t", "/f"], {
                    stdio: "ignore", windowsHide: true,
                })
                killer.once("error", () => child.kill("SIGKILL"))
            }
        } catch (error) {
            if (error.code !== "ESRCH") throw error
        }
    }
    signal.addEventListener("abort", stop, { once: true })
    return new Promise((accept, reject) => {
        child.once("error", reject)
        child.once("close", (code, reason) => {
            if (signal.aborted) return reject(signal.reason)
            if (reason) return reject(new Error("Command terminated by " + reason))
            accept({
                stdout: Buffer.concat(stdout).toString(), stderr: Buffer.concat(stderr).toString(),
                exit_code: code, truncated,
            })
        })
        child.stdin.on("error", (error) => {
            if (error.code !== "EPIPE") {
                stop()
                reject(error)
            }
        })
        child.stdin.end(request.stdin)
    }).finally(() => signal.removeEventListener("abort", stop))
}

function hostPath(root, path) {
    if (process.platform === "win32" && (path === "/workspace" || path.startsWith("/workspace/"))) {
        return resolve(root, path.slice("/workspace/".length))
    }
    return resolve(root, path)
}

// Find the closest existing parent before applying OpenCode's directory and file rules.
// A dangling link must never turn an approved new name into a write somewhere else.
async function fileTarget(root, path) {
    const absolute = hostPath(root, path)
    let ancestor = absolute
    for (;;) {
        try {
            const canonical = await realpath(ancestor)
            return resolve(canonical, relative(ancestor, absolute))
        } catch (error) {
            if (error.code !== "ENOENT") throw error
        }
        try {
            if ((await lstat(ancestor)).isSymbolicLink()) {
                throw new Error("Nanocode cannot follow a dangling link.")
            }
        } catch (error) {
            if (error.code !== "ENOENT") throw error
        }
        const parent = dirname(ancestor)
        if (parent.length >= ancestor.length) throw new Error("No existing workspace ancestor.")
        ancestor = parent
    }
}

async function replaceFile(target, data) {
    let mode
    try {
        const stat = await lstat(target)
        if (!stat.isFile()) throw new Error("Nanocode can write regular files only.")
        mode = stat.mode
    } catch (error) {
        if (error.code !== "ENOENT") throw error
    }
    const temporary = join(dirname(target), ".rune-" + randomUUID())
    const file = await open(temporary, "wx", mode ?? 0o666)
    try {
        try {
            await file.writeFile(data)
            if (mode !== undefined) await file.chmod(mode & 0o777)
        } finally {
            await file.close()
        }
        await rename(temporary, target)
    } finally {
        await unlink(temporary).catch((error) => { if (error.code !== "ENOENT") throw error })
    }
}

async function untilAborted(request, signal) {
    // Permission replies can arrive after OpenCode has cancelled the turn.
    let cancel
    const cancelled = new Promise((_, reject) => { cancel = () => reject(signal.reason) })
    signal.addEventListener("abort", cancel, { once: true })
    try {
        signal.throwIfAborted()
        await Promise.race([request, cancelled])
        signal.throwIfAborted()
    } finally {
        signal.removeEventListener("abort", cancel)
    }
}

function authorize(ctx, headers) {
    const sessionID = headers["x-rune-session"]
    const agent = headers["x-rune-agent"]
    return async (action, resource, signal, metadata = {}) => {
        signal.throwIfAborted()
        if (!sessionID || headers["x-rune-kind"] !== "primary") {
            throw new Error("Workspace access requires an active OpenCode session.")
        }
        if (agent === "plan" && action !== "read" && action !== "external_directory") {
            throw new Error("Plan mode is read-only.")
        }
        await untilAborted(ctx.permission.assert({
            sessionID, agent, action, resources: [resource], metadata,
        }), signal)
    }
}

export function workspaceHost(ctx, headers, turnSignal, root) {
    const allow = authorize(ctx, headers)
    async function resource(path, directory, signal) {
        const local = relative(root, path)
        if (!(local === ".." || local.startsWith(".." + sep) || isAbsolute(local))) {
            return (local || ".").split(sep).join("/")
        }
        await allow("external_directory", join(directory, "*").split(sep).join("/"), signal)
        return path.split(sep).join("/")
    }
    async function target(path, action, metadata) {
        const file = await fileTarget(root, path)
        const name = await resource(file, dirname(file), turnSignal)
        await allow(action, name, turnSignal, metadata)
        if (await fileTarget(root, path) !== file) throw new Error("File moved during approval.")
        return file
    }
    async function read(path) {
        return readBytes(await target(path, "read"))
    }
    async function write(path, data, append = false) {
        if (Buffer.byteLength(data) > fileBytesMax) throw new Error("Nanocode file exceeds 4 MiB.")
        const file = await target(path, "edit", { operation: append ? "append" : "write" })
        await mkdir(dirname(file), { recursive: true })
        turnSignal.throwIfAborted()
        if (!append) return replaceFile(file, data)
        const handle = await open(file, "a")
        try { await handle.writeFile(data) } finally { await handle.close() }
    }
    return {
        read: async (path) => (await read(path))?.toString("utf8") ?? null,
        readBytes: async (path) => {
            const data = await read(path)
            if (!data) throw new Error("File does not exist: " + path)
            return data
        },
        write, writeBytes: write,
        async remove(path) {
            // Unlink the named entry, including a link, without following its final component.
            const absolute = hostPath(root, path)
            const directory = await realpath(dirname(absolute))
            const entry = join(directory, basename(absolute))
            await allow("edit", await resource(entry, directory, turnSignal), turnSignal,
                { operation: "remove" })
            if (await realpath(dirname(absolute)) !== directory) {
                throw new Error("Directory moved during approval.")
            }
            await unlink(entry)
        },
        async run(request, signal) {
            const cwd = await realpath(hostPath(root, request.cwd || root))
            const active = AbortSignal.any([signal, turnSignal])
            await resource(cwd, cwd, active)
            await allow("shell", request.command, active, { cwd, nanocode: true })
            const ms = Math.min(request.timeout_ms ?? commandTimeMaxMs, commandTimeMaxMs)
            const timeout = AbortSignal.timeout(Math.max(1, ms))
            return commandRun({ ...request, cwd }, AbortSignal.any([active, timeout]))
        },
    }
}
