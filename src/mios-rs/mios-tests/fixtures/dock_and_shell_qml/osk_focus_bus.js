// AI-hint: Private D-Bus buses, a compositor socket and one accessible application, to run the focus reporter against.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_osk_focus.rs, src/mios-rs/mios-tests/src/dock_and_shell_qml/greeter_and_install.rs
// Usage: node osk_focus_bus.js REPORTER...   with XDG_RUNTIME_DIR set to a private folder.
const { spawn } = require("child_process"), net = require("net"), fs = require("fs"), assert = require("assert")
const dir = process.env.XDG_RUNTIME_DIR, reporter = process.argv.slice(2), left = new Set()
process.on("exit", () => left.forEach(p => p.kill("SIGKILL")))
setTimeout(() => { console.error("timed out"); process.exit(1) }, 40000)
const until = async (what, done) => {
    for (let i = 0; !done(); i++) { assert(i < 400, "never: " + what); await new Promise(r => setTimeout(r, 25)) }
}
const start = (command, args, env) => {
    const p = spawn(command, args, { env })
    left.add(p); p.out = ""; p.err = ""
    p.stdout.on("data", d => p.out += d); p.stderr.on("data", d => p.err += d)
    p.ended = new Promise(r => p.on("close", code => { left.delete(p); r(code) }))
    return p
}

// Little-endian D-Bus marshalling, only what these messages need.
class Writer {
    bytes = []
    pad(n) { while (this.bytes.length % n) this.bytes.push(0); return this }
    u(v) { this.pad(4); const b = Buffer.alloc(4); b.writeUInt32LE(v >>> 0); this.bytes.push(...b); return this }
    s(v) { this.u(Buffer.byteLength(v)); this.bytes.push(...Buffer.from(v), 0); return this }
    g(v) { this.bytes.push(v.length, ...Buffer.from(v), 0); return this }
    array(align, fill) {
        this.u(0); const at = this.bytes.length - 4; this.pad(align); const from = this.bytes.length
        fill(this); const b = Buffer.alloc(4); b.writeUInt32LE(this.bytes.length - from)
        this.bytes.splice(at, 4, ...b); return this
    }
}
let serial = 0
const message = (type, fields, signature, body) => {
    const w = new Writer(), b = new Writer()
    body?.(b)
    w.bytes.push(108, type, 0, 1); w.u(b.bytes.length).u(++serial)
    w.array(8, h => [...fields, ...(signature ? [[8, "g", signature]] : [])].forEach(([code, kind, value]) => {
        h.pad(8).bytes.push(code); h.g(kind); h[{ o: "s" }[kind] || kind](value)
    })).pad(8)
    return Buffer.from([...w.bytes, ...b.bytes])
}
const parse = data => {
    const align = (at, n) => Math.ceil(at / n) * n, end = 16 + data.readUInt32LE(12), found = { type: data[1], serial: data.readUInt32LE(8) }
    for (let at = 16; at < end;) {
        at = align(at, 8); const code = data[at], kind = String.fromCharCode(data[at + 2]); at += 4
        const size = kind === "g" ? data[at] : data.readUInt32LE(at), text = at + (kind === "g" ? 1 : 4)
        if (kind === "u") { found[code] = size; at += 4 } else { found[code] = data.toString("utf8", text, text + size); at = text + size + 1 }
    }
    const from = align(end, 8), size = data.readUInt32LE(4)
    return { ...found, path: found[1], member: found[3], sender: found[7], body: data.subarray(from, from + size), size: from + size }
}
// Connects, takes the names, and answers calls with `reply(call)`: [signature, body writer].
const connect = async (path, names, reply) => {
    const s = net.connect(path), got = []
    let data = Buffer.alloc(0), ready = false
    s.on("error", () => { })
    s.on("data", d => {
        data = Buffer.concat([data, d])
        if (!ready) {
            assert(data.toString().startsWith("OK "), data.toString()); ready = true; data = Buffer.alloc(0)
            return s.write("BEGIN\r\n")
        }
        while (data.length >= 16) {
            if (data.length < Math.ceil((16 + data.readUInt32LE(12)) / 8) * 8 + data.readUInt32LE(4)) break
            const m = parse(data); data = data.subarray(m.size)
            if (m.type !== 1) { got.push(m); continue }
            const [signature, body] = reply(m)
            s.write(message(2, [[5, "u", m.serial], [6, "s", m.sender]], signature, body))
        }
    })
    s.write("\0AUTH EXTERNAL " + Buffer.from(String(process.getuid())).toString("hex") + "\r\n")
    await until("a bus connection", () => ready)
    const ask = (member, signature, body) => s.write(message(1, [[1, "o", "/org/freedesktop/DBus"], [2, "s", "org.freedesktop.DBus"],
        [3, "s", member], [6, "s", "org.freedesktop.DBus"]], signature, body))
    ask("Hello")
    names.forEach(name => ask("RequestName", "su", b => b.s(name).u(0)))
    await until("the bus names", () => got.filter(m => m.type === 2).length > names.length)
    const hello = got.find(m => m.type === 2)
    return { s, name: hello.body.toString("utf8", 4, hello.body.length - 1) }
}
const bus = async path => {
    const p = start("dbus-daemon", ["--session", "--nofork", "--nopidfile", "--print-address", "--address=unix:path=" + path], process.env)
    // Its socket file is there before it listens; the address is printed after.
    await until("a private bus", () => p.out).catch(e => { throw Error(`${e.message}: ${p.exitCode} ${p.err}`) })
    return p
}

const FIELD = 1 << 7 | 1 << 8 | 1 << 12 | 1 << 24   // editable, enabled, focused, sensitive
const application = async (path, state) => {
    let app
    const node = object => b => b.array(8, a => object && a.s(app.name).s(object))
    const frame = b => b.g("(so)").pad(8).s(app.name).s("/frame")
    app = await connect(path, ["org.a11y.atspi.Registry"], call => {
        const field = call.path === "/entry"
        switch (call.member) {
        case "RegisterEvent":
            assert.equal(call.body.toString("utf8", 4, 32), "object:state-changed:focused")
            state.registered = true
            return []
        case "GetChildren": return ["a(so)", node(state.found && "/app")]
        case "GetMatches": {   // rule: all of these states; then sort, at most two, traverse
            const end = call.body.length
            assert.deepEqual([call.path, call.body.readUInt32LE(0), call.body.readUInt32LE(4), call.body.readUInt32LE(8)], ["/app", 8, FIELD, 0])
            assert.deepEqual([12, 8, 4].map(back => call.body.readUInt32LE(end - back)), [1, 2, 1])
            state.queries++
            return ["a(so)", node(state.focused && "/entry")]
        }
        case "GetRole": return ["u", b => b.u(field ? 40 : 23)]
        case "GetState": return ["au", b => b.array(4, a => a.u(!field ? 2 : state.focused ? FIELD : FIELD & ~(1 << 12)).u(0))]
        case "Get": return ["v", frame]
        }
        assert.fail("asked for " + call.member)   // never a field's text or name
    })
    app.focus = on => {
        state.focused = on
        app.s.write(message(4, [[1, "o", "/entry"], [2, "s", "org.a11y.atspi.Event.Object"], [3, "s", "StateChanged"]], "siiva{sv}",
            b => { b.s("focused").u(+on).u(0).g("s").s("DO_NOT_READ").array(8, () => { }) }))
    }
    return app
}

(async () => {
    const window = `${dir}/hypr/test_1/.socket.sock`
    fs.mkdirSync(`${dir}/hypr/test_1`, { recursive: true })
    net.createServer(s => s.on("data", d => d.toString() === "j/activewindow"
        && s.end(JSON.stringify({ address: "0x123", pid: process.pid, mapped: true })))).listen(window)
    let address = "unix:path=" + dir + "/missing"
    await bus(dir + "/session")
    await connect(dir + "/session", ["org.a11y.Bus"], call => {
        assert.equal(call.member, "GetAddress")
        return ["s", b => b.s(address)]
    })
    const report = () => start(reporter[0], reporter.slice(1), { ...process.env, HYPRLAND_INSTANCE_SIGNATURE: "test_1",
        DBUS_SESSION_BUS_ADDRESS: "unix:path=" + dir + "/session" })
    const stale = report()
    assert.deepEqual([await stale.ended, stale.out, stale.err.trim()], [1, "", "mios-osk-focus: accessibility-bus-unavailable"])

    // The field is focused before or after the reporter starts, or later without an event, as when its window comes back; then it loses focus, the reporter is stopped or its bus ends.
    // Every run is a fresh reporter that asks the same session service for the new bus.
    for (const [n, [when, end]] of [["before", "bus"], ["after", "blur"], ["after", "stop"], ["untold", "stop"]].entries()) {
        const path = `${dir}/a11y-${n}`, daemon = await bus(path), before = when === "before", state = { found: when !== "after", focused: before, queries: 0 }
        const app = await application(path, state)
        address = "unix:path=" + path
        const p = report(), rows = () => p.out.split("\n").filter(Boolean).map(JSON.parse), last = () => rows().at(-1)
        await until("registration", () => state.registered)
        if (when === "after") { await until("the first line", () => p.out); app.focus(true) }
        if (when === "untold") { await until("the search of a new window", () => state.queries === 2); state.focused = true }
        await until("the focused field: " + p.err, () => last()?.address === "0x123")
        assert.equal(last().sensitive, true)
        if (end === "blur") { app.focus(false); await until("the blur", () => last().address === "") }
        end === "bus" ? daemon.kill() : p.kill("SIGTERM")
        const code = await p.ended
        assert.deepEqual([code, p.err.trim()], end === "bus" ? [1, "mios-osk-focus: bus-closed"] : [0, ""])
        assert.equal(last().address, "", "the last field is not cleared")
        assert.equal(state.queries, { before: 1, after: 0, untold: 3 }[when], "asked too often, or for a field it had")
        rows().forEach(row => assert.deepEqual(Object.keys(row).sort(), ["address", "generation", "sensitive"]))
        daemon.kill()
    }
    console.log("focus reporter passed")
    process.exit(0)
})().catch(e => { console.error(e); process.exit(1) })
