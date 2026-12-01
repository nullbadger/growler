import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { Cbor, Wire } from "./src/client.js"

const cbor = new Cbor()
let captured = null

globalThis.fetch = async (_url, init) => {
  captured = cbor.decode(init.body)
  const pets = {}
  const root = captured.$root.pets
  for (const [key, node] of Object.entries(root)) {
    const id = node.$args.id
    pets[key] = id === 1 ? { name: "doggie", category: { name: "Dogs" } } : { name: "kitty" }
  }
  const bytes = cbor.encode({
    v: 1,
    id: captured.id,
    status: "ok",
    data: { $root: { pets } },
  })
  return {
    ok: true,
    status: 200,
    arrayBuffer: async () => bytes,
  }
}

const client = new Wire({ url: "http://127.0.0.1/growler" })
const [first, second] = await Promise.all([
  client.openCall(["pets", "get"], { id: 1 }).field("name").value(),
  client.openCall(["pets", "get"], { id: 2 }).field("name").value(),
])
if (first !== "doggie" || second !== "kitty") {
  console.error("values", first, second)
  process.exit(1)
}
const gets = Object.values(captured.$root.pets)
if (gets.length !== 2) {
  console.error("expected one POST with two gets", captured)
  process.exit(1)
}
const aliased = Object.entries(captured.$root.pets).find(([, node]) => node.$field === "get")
if (!aliased || aliased[1].$args.id !== 2) {
  console.error("second get was not aliased", captured.$root.pets)
  process.exit(1)
}
const category = await client.openCall(["pets", "get"], { id: 1 }).field("category").field("name").value()
if (category !== "Dogs") {
  console.error("category", category)
  process.exit(1)
}

captured = null
const wire = new Wire({ url: "http://127.0.0.1/growler" })
const root = wire.openCall(["book"], { id: 1 })
const named = Promise.all([
  root.field("author").method("friend", { id: 1 }).field("name").value(),
  root.field("author").method("friend", { id: 2 }).field("name").value(),
])
await named.catch(() => {})
const author = captured?.$root?.book?.author
const friendNodes = author ? Object.values(author).filter((node) => node.$args || node.$field) : []
if (friendNodes.length < 2) {
  console.error("nested friend calls were not aliased", captured?.$root)
  process.exit(1)
}
captured = null
let leafError = null
let fetchValue = null
globalThis.fetch = async () => {
  const bytes = cbor.encode({
    v: 1,
    id: "n",
    status: "partial",
    data: { $root: { me: null, pet: { name: { $error: { code: "not_found", message: "gone" } } } } },
  })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
const partial = new Wire({ url: "http://127.0.0.1/growler" })
const leaf = partial.openCall(["me"]).field("name").value()
const tree = partial.openCall(["pet"]).field("name").fetch(true)
const [leafResult, treeResult] = await Promise.allSettled([leaf, tree])
leafError = leafResult.status === "rejected" ? leafResult.reason : null
fetchValue = treeResult.status === "fulfilled" ? treeResult.value : treeResult.reason
if (!leafError || leafError.code !== "not_found") {
  console.error("null ancestor should reject the leaf", leafResult)
  process.exit(1)
}
if (!fetchValue || !fetchValue.$error) {
  console.error("fetch should keep the slot error", fetchValue)
  process.exit(1)
}
globalThis.fetch = async (_url, init) => {
  captured = cbor.decode(init.body)
  const lines = {}
  for (const [key, node] of Object.entries(captured.$root.tape)) {
    lines[key] = node.$slice
      ? Array.from({ length: node.$slice[1] - node.$slice[0] }, (_, index) => ({ text: `line-${node.$slice[0] + index}` }))
      : { text: `line-${node.$at}` }
  }
  const bytes = cbor.encode({ v: 1, id: captured.id, status: "ok", data: { $root: { tape: lines } } })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
const windows = new Wire({ url: "http://127.0.0.1/growler" })
const [line0, line1] = await Promise.all([
  windows.openCall(["tape", "lines"]).at(0).field("text").value(),
  windows.openCall(["tape", "lines"]).at(1).field("text").value(),
])
assert.equal(line0, "line-0")
assert.equal(line1, "line-1")
assert.deepEqual(Object.values(captured.$root.tape).map((node) => node.$at), [0, 1])
assert.equal(Object.values(captured.$root.tape)[1].$field, "lines")
const slice = await windows.openCall(["tape", "lines"]).slice(1, 3).fetch({ text: true })
assert.deepEqual(slice, [{ text: "line-1" }, { text: "line-2" }])
assert.deepEqual(captured.$root.tape.lines.$slice, [1, 3])

globalThis.fetch = async (_url, init) => {
  captured = cbor.decode(init.body)
  const bytes = cbor.encode({
    v: 1,
    id: captured.id,
    status: "ok",
    data: { $root: { desk: { board: { open: { ident: "UA100" } }, fileDelay: { slipped: 15 } } } },
  })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
const desk = new Wire({ url: "http://127.0.0.1/growler" })
const ident = await desk.openCall(["desk", "board"]).field("open").at(0).field("ident").value()
assert.equal(ident, "UA100")
assert.deepEqual(captured.$root.desk.board.open, { $at: 0, ident: true })
await desk.openCall(["desk", "board"]).field("open").slice(0, 2).fetch({ ident: true })
assert.deepEqual(captured.$root.desk.board.open, { $slice: [0, 2], ident: true })
await desk.openCall(["desk", "board"]).field("open").read((flight) => { flight.ident })
assert.deepEqual(captured.$root.desk.board.open, { ident: true })

const delay = { input: { flightId: 4, minutes: 15, note: "flow" } }
const writes = new Wire({ url: "http://127.0.0.1/growler" })
const delayCall = writes.openCall(["desk", "fileDelay"], delay, { mutate: true })
await delayCall.fetch({ slipped: true })
const idempotency = captured.idempotency
assert.equal(typeof idempotency, "string")
assert.deepEqual(captured.$root.desk.fileDelay.$args, delay)
await delayCall.fetch({ slipped: true })
assert.equal(captured.idempotency, idempotency)
await writes.openCall(["desk", "fileDelay"], delay, { mutate: true }).fetch({ slipped: true })
assert.notEqual(captured.idempotency, idempotency)
await writes.openCall(["desk", "fileDelay"], { input: { ...delay.input, minutes: 30 } }, { mutate: true }).fetch({ slipped: true })
assert.notEqual(captured.idempotency, idempotency)
await writes.openCall(["desk", "fileDelay"], delay, { mutate: true, idempotency: "chosen" }).fetch({ slipped: true })
assert.equal(captured.idempotency, "chosen")

const short = cbor.decodeOne(Uint8Array.of(0x63, 0x61))
assert.equal(short.incomplete, true)
assert.throws(() => cbor.encode(2n ** 64n))
const snapshot = cbor.encode({ v: 1, id: "s", status: "ok", seq: 1, data: { $root: { text: "hello" } } })
const split = snapshot.length - 2
const head = snapshot.subarray(0, split)
const tail = snapshot.subarray(split)
assert.equal(cbor.decodeOne(head).incomplete, true)
const joined = new Uint8Array(snapshot.length)
joined.set(head, 0)
joined.set(tail, split)
assert.equal(cbor.decode(joined).data.$root.text, "hello")

const snapshotUtf8 = cbor.encode({ v: 1, id: "s", status: "ok", seq: 1, data: { $root: { text: "héllo" } } })
for (let split = 0; split < snapshotUtf8.length; split += 1) {
  assert.equal(cbor.decodeOne(snapshotUtf8.subarray(0, split)).incomplete, true, `split ${split}`)
}
assert.equal(cbor.decode(snapshotUtf8).data.$root.text, "héllo")
assert.throws(() => cbor.decode(snapshotUtf8.subarray(0, snapshotUtf8.length - 1)))
let rebuilt = new Uint8Array(0)
let yielded = null
for (const byte of snapshotUtf8) {
  rebuilt = concatBytes(rebuilt, Uint8Array.of(byte))
  const decoded = cbor.decodeOne(rebuilt)
  if (decoded.incomplete) continue
  yielded = decoded.value
  rebuilt = rebuilt.subarray(decoded.used)
}
assert.equal(yielded.data.$root.text, "héllo")
assert.equal(rebuilt.length, 0)
const secondItem = cbor.encode({ v: 1, id: "t", status: "ok", seq: 2, data: { $root: { text: "o" } } })
const packed = concatBytes(snapshotUtf8, secondItem)
const firstItem = cbor.decodeOne(packed)
const nextItem = cbor.decodeOne(packed.subarray(firstItem.used))
assert.equal(firstItem.value.data.$root.text, "héllo")
assert.equal(nextItem.value.data.$root.text, "o")

function concatBytes(left, right) {
  const out = new Uint8Array(left.length + right.length)
  out.set(left, 0)
  out.set(right, left.length)
  return out
}

function chunked(bytes, size) {
  let offset = 0
  return new ReadableStream({
    pull(controller) {
      if (offset >= bytes.length) {
        controller.close()
        return
      }
      const end = Math.min(offset + size, bytes.length)
      controller.enqueue(bytes.subarray(offset, end))
      offset = end
    },
  })
}

globalThis.fetch = async () => ({
  ok: true,
  status: 200,
  body: chunked(snapshotUtf8, 1),
})
const live = new Wire({ url: "http://live.invalid/growler" }).open(["text"], {}, { text: true })
const liveItem = await live.snapshots.next()
assert.equal(liveItem.value.data.$root.text, "héllo")
live.close()
await live.snapshots.return()

globalThis.fetch = async (_url, init) => {
  captured = cbor.decode(init.body)
  const pets = {}
  for (const [key, node] of Object.entries(captured.$root.pets)) {
    pets[key] = { name: String(node.$args.id) }
  }
  const bytes = cbor.encode({ v: 1, id: captured.id, status: "ok", data: { $root: { pets } } })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
const big = new Wire({ url: "http://bigint.invalid/growler" })
const settled = await Promise.race([
  Promise.all([
    big.openCall(["pets", "get"], { id: 2n ** 60n, note: new Uint8Array([1, 2]) }).field("name").value(),
    big.openCall(["pets", "get"], { id: 2n ** 60n, note: new Uint8Array([1, 2]) }).field("name").value(),
    big.openCall(["pets", "get"], { id: (2n ** 60n) + 1n }).field("name").value(),
  ]).then((values) => ({ values })),
  new Promise((resolve) => setTimeout(() => resolve({ hung: true }), 200)),
])
assert.equal(settled.hung, undefined)
assert.equal(settled.values[0], String(2n ** 60n))
assert.equal(settled.values[2], String((2n ** 60n) + 1n))
assert.equal(Object.keys(captured.$root.pets).length, 2)

globalThis.fetch = async (_url, init) => {
  captured = cbor.decode(init.body)
  const bytes = cbor.encode({
    v: 1,
    id: captured.id,
    status: "ok",
    data: { $root: { item: { state: { active: { secret: "x" }, idle: { since: 1 } } } } },
  })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
const branches = new Wire({ url: "http://on.invalid/growler" })
const [secret, since] = await Promise.all([
  branches.openCall(["item"]).field("state").variant("active").field("secret").value(),
  branches.openCall(["item"]).field("state").variant("idle").field("since").value(),
])
assert.equal(secret, "x")
assert.equal(since, 1)
assert.equal(captured.$root.item.state.$on.active.secret, true)
assert.equal(captured.$root.item.state.$on.idle.since, true)

globalThis.fetch = async () => {
  const bytes = cbor.encode({
    v: 1,
    id: "e",
    status: "partial",
    data: { $root: { ping: { $error: { code: "not_found", message: "gone" } } } },
  })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
const rootError = new Wire({ url: "http://root-error.invalid/growler" })
const [rootLeaf, rootTree] = await Promise.allSettled([
  rootError.openCall(["ping"]).value(),
  rootError.openCall(["ping"]).fetch(true),
])
assert.equal(rootLeaf.status, "rejected")
assert.equal(rootLeaf.reason.code, "not_found")
assert.equal(rootTree.status, "fulfilled")
assert.equal(rootTree.value.$error.code, "not_found")

globalThis.fetch = async () => ({
  ok: true,
  status: 200,
  headers: { get: () => "999999999" },
  arrayBuffer: async () => {
    throw new Error("body should not be read")
  },
})
await assert.rejects(
  new Wire({ url: "http://cap.invalid/growler", maxBytes: 16 }).openCall(["ping"]).value(),
  (error) => error.code === "too_large",
)

const corpus = JSON.parse(readFileSync(new URL("../../conformance/cbor.json", import.meta.url), "utf8"))
for (const vector of corpus) {
  const bytes = unhex(vector.hex)
  if (vector.incomplete) {
    assert.equal(cbor.decodeOne(bytes).incomplete, true, vector.name)
    assert.throws(() => cbor.decode(bytes), vector.name)
    continue
  }
  if (vector.reject) {
    let rejected = false
    try {
      const decoded = cbor.decodeOne(bytes)
      rejected = Boolean(decoded.incomplete)
    } catch {
      rejected = true
    }
    assert.equal(rejected, true, vector.name)
    assert.throws(() => cbor.decode(bytes), vector.name)
    continue
  }
  const value = cbor.decode(bytes)
  if (vector.int != null) assert.equal(BigInt(value), BigInt(vector.int), vector.name)
  if (vector.text != null) assert.equal(value, vector.text, vector.name)
  if (vector.float != null) assert.equal(value, vector.float, vector.name)
  if (vector.ownKey) {
    assert.equal(Object.prototype.hasOwnProperty.call(value, vector.ownKey), true, vector.name)
    assert.equal(value[vector.ownKey], vector.ownValue, vector.name)
    assert.equal(Object.getPrototypeOf(value), Object.prototype, vector.name)
  }
}
const selection = JSON.parse(readFileSync(new URL("../../conformance/selection.json", import.meta.url), "utf8"))
assert.equal(typeof selection.schema, "string")
assert.ok(selection.cases.length > 0)

function unhex(hex) {
  const out = new Uint8Array(hex.length / 2)
  for (let i = 0; i < out.length; i += 1) out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16)
  return out
}

const deniedBytes = cbor.encode({
  v: 1,
  id: "e",
  status: "error",
  error: { code: "unauthorized", message: "missing caller" },
})
globalThis.fetch = async () => ({
  ok: false,
  status: 401,
  headers: { get: () => null },
  arrayBuffer: async () => deniedBytes,
})
await assert.rejects(
  () => new Wire({ url: "http://127.0.0.1/growler" }).openCall(["pets", "get"], { id: 1 }).field("name").value(),
  (error) => error.code === "unauthorized" && error.message === "missing caller",
)

let aborted = false
globalThis.fetch = (_url, init) => new Promise((_resolve, reject) => {
  init.signal.addEventListener("abort", () => {
    aborted = true
    reject(Object.assign(new Error("aborted"), { name: "AbortError" }))
  })
})
await assert.rejects(
  () => new Wire({ url: "http://127.0.0.1/growler", timeoutMs: 20 }).openCall(["pets", "get"], { id: 1 }).field("name").value(),
)
assert.equal(aborted, true)

console.log("ok")
