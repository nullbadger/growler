import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { Cbor, GrowlerError, Wire } from "./client.js"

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

const corpus = JSON.parse(readFileSync(new URL("../crates/growler/tests/corpus/cbor.json", import.meta.url), "utf8"))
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
const selection = JSON.parse(readFileSync(new URL("../crates/growler/tests/corpus/selection.json", import.meta.url), "utf8"))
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
// A client timeout is a protocol error code, not a bare AbortError.
await assert.rejects(
  () => new Wire({ url: "http://127.0.0.1/growler", timeoutMs: 20 }).openCall(["pets", "get"], { id: 1 }).field("name").value(),
  (error) => error instanceof GrowlerError && error.code === "timeout",
)
assert.equal(aborted, true)
// An abort by the caller's own signal stays an abort.
const userAbort = new AbortController()
const abortedCall = new Wire({ url: "http://127.0.0.1/growler", signal: userAbort.signal }).openCall(["pets", "get"], { id: 1 }).field("name").value()
setTimeout(() => userAbort.abort(), 5)
await assert.rejects(() => abortedCall, (error) => error.name === "AbortError")

// A write is sent once, however many of its fields are read.
const posts = []
const okFetch = (data) => async (_url, init) => {
  const request = cbor.decode(init.body)
  posts.push(request)
  const bytes = cbor.encode({ v: 1, id: request.id, status: "ok", data: { $root: data(request) } })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
globalThis.fetch = okFetch(() => ({ pets: { add: { id: 7, name: "rex" } } }))
const pets = new Wire({ url: "http://write.invalid/growler" })
const add = pets.openCall(["pets", "add"], { name: "rex" }, { mutate: true })
const [addedId, addedName] = await Promise.all([add.field("id").value(), add.field("name").value()])
assert.equal(addedId, 7)
assert.equal(addedName, "rex")
assert.equal(posts.length, 1, "two leaves of one write are one POST")
assert.deepEqual(posts[0].$root.pets.add, { $args: { name: "rex" }, id: true, name: true })
assert.equal(typeof posts[0].idempotency, "string")
// The same reads again are a retry: same key, same selection.
await Promise.all([add.field("id").value(), add.field("name").value()])
assert.equal(posts.length, 2)
assert.equal(posts[1].idempotency, posts[0].idempotency)
assert.deepEqual(posts[1].$root, posts[0].$root)
// Another selection under the same key is refused here, before it can become a second write.
await assert.rejects(
  () => add.field("id").value(),
  (error) => error.code === "conflict" && /one turn/.test(error.message),
)
assert.equal(posts.length, 2)
// Two writes in one turn are two POSTs with two keys. Reads do not carry a key.
posts.length = 0
await Promise.all([
  pets.openCall(["pets", "add"], { name: "a" }, { mutate: true }).field("id").value(),
  pets.openCall(["pets", "add"], { name: "b" }, { mutate: true }).field("id").value(),
  pets.openCall(["pets", "add"], { name: "c" }).field("id").value(),
])
assert.equal(posts.length, 3)
const sentKeys = posts.map((post) => post.idempotency)
assert.equal(sentKeys.filter((key) => key === undefined).length, 1)
assert.equal(new Set(sentKeys).size, 3)
// A write method on a value is a write of its own.
posts.length = 0
globalThis.fetch = okFetch(() => ({ pets: { get: { rename: { name: "max" }, name: "rex" } } }))
const pet = pets.openCall(["pets", "get"], { id: 7 })
const rename = pet.method("rename", { to: "max" }, { mutate: true })
const [oldName, newName] = await Promise.all([pet.field("name").value(), rename.field("name").value()])
assert.equal(oldName, "rex")
assert.equal(newName, "max")
assert.equal(posts.length, 2)
assert.equal(posts[0].idempotency, undefined)
assert.equal(typeof posts[1].idempotency, "string")

// An error or a null above the method is the answer for everything below it.
globalThis.fetch = okFetch(() => ({
  flights: { $error: { code: "forbidden", message: "flights" } },
  fleet: null,
}))
const blocked = new Wire({ url: "http://path.invalid/growler" })
const [deniedLeaf, deniedTree, nullLeaf, nullTree] = await Promise.allSettled([
  blocked.openCall(["flights", "get"], { id: 1 }).field("ident").value(),
  blocked.openCall(["flights", "get"], { id: 1 }).fetch({ ident: true }),
  blocked.openCall(["fleet", "get"], { id: 1 }).field("tail").value(),
  blocked.openCall(["fleet", "get"], { id: 1 }).fetch({ tail: true }),
])
assert.equal(deniedLeaf.reason?.code, "forbidden")
assert.equal(deniedTree.value?.$error?.code, "forbidden")
assert.equal(nullLeaf.reason?.code, "not_found")
assert.equal(nullTree.value, null)

// A key the server did not send is not found on Object.prototype instead.
globalThis.fetch = okFetch(() => ({ pet: { name: "rex" } }))
const proto = new Wire({ url: "http://proto.invalid/growler" })
await assert.rejects(
  () => proto.openCall(["pet"]).field("constructor").value(),
  (error) => error.code === "not_found",
)
await assert.rejects(
  () => proto.openCall(["toString"]).value(),
  (error) => error.code === "not_found",
)

// Reads that share a POST do not share a failure of the combination.
let combined = 0
let single = 0
globalThis.fetch = async (_url, init) => {
  const request = cbor.decode(init.body)
  const keys = Object.keys(request.$root.pets)
  if (keys.length > 1) {
    combined += 1
    const bytes = cbor.encode({ v: 1, id: request.id, status: "error", error: { code: "bad_selection", message: "selection cost 1200 exceeds 1000" } })
    return { ok: false, status: 400, headers: { get: () => null }, arrayBuffer: async () => bytes }
  }
  single += 1
  const id = request.$root.pets[keys[0]].$args.id
  if (id === 3) {
    const bytes = cbor.encode({ v: 1, id: request.id, status: "error", error: { code: "bad_selection", message: "selection cost 1200 exceeds 1000" } })
    return { ok: false, status: 400, headers: { get: () => null }, arrayBuffer: async () => bytes }
  }
  const bytes = cbor.encode({ v: 1, id: request.id, status: "ok", data: { $root: { pets: { [keys[0]]: { name: `pet-${id}` } } } } })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
const crowd = new Wire({ url: "http://split.invalid/growler" })
const split3 = await Promise.allSettled([1, 2, 3].map((id) => crowd.openCall(["pets", "get"], { id }).field("name").value()))
assert.equal(combined, 1)
assert.equal(single, 3)
assert.deepEqual(split3.map((result) => result.status), ["fulfilled", "fulfilled", "rejected"])
assert.equal(split3[0].value, "pet-1")
assert.equal(split3[2].reason.code, "bad_selection")
// A call that ran and whose answer does not fit says so at `$root`. Reads
// that shared the POST are sent again alone, as for an envelope failure.
combined = 0
single = 0
const tooLarge = { $error: { code: "too_large", message: "response is too large" } }
globalThis.fetch = async (_url, init) => {
  const request = cbor.decode(init.body)
  const keys = Object.keys(request.$root.pets)
  const id = request.$root.pets[keys[0]].$args.id
  const alone = keys.length === 1 && id !== 3
  if (keys.length > 1) combined += 1
  else single += 1
  const $root = alone ? { pets: { [keys[0]]: { name: `pet-${id}` } } } : tooLarge
  const bytes = cbor.encode({ v: 1, id: request.id, status: alone ? "ok" : "partial", data: { $root } })
  return { ok: true, status: 200, arrayBuffer: async () => bytes }
}
const large = await Promise.allSettled([1, 2, 3].map((id) => crowd.openCall(["pets", "get"], { id }).field("name").value()))
assert.equal(combined, 1)
assert.equal(single, 3)
assert.deepEqual(large.map((result) => result.status), ["fulfilled", "fulfilled", "rejected"])
assert.equal(large[1].value, "pet-2")
assert.equal(large[2].reason.code, "too_large")
// `fetch` resolves to the error, as for any ancestor that is one.
assert.deepEqual(await crowd.openCall(["pets", "get"], { id: 3 }).fetch({ name: true }), tooLarge)
// A failure that is the same for every read is not multiplied.
combined = 0
globalThis.fetch = async () => {
  combined += 1
  return { ok: false, status: 401, headers: { get: () => null }, arrayBuffer: async () => deniedBytes }
}
const refusedAll = await Promise.allSettled([1, 2].map((id) => crowd.openCall(["pets", "get"], { id }).field("name").value()))
assert.equal(combined, 1)
assert.deepEqual(refusedAll.map((result) => result.reason?.code), ["unauthorized", "unauthorized"])

// Numbers. An integral number is an int while it fits i64. The rest are floats.
const float64 = (value) => {
  const bytes = new Uint8Array(9)
  bytes[0] = 0xfb
  new DataView(bytes.buffer).setFloat64(1, value, false)
  return bytes
}
assert.deepEqual(cbor.encode(1e19), float64(1e19))
assert.deepEqual(cbor.encode(1e300), float64(1e300))
assert.deepEqual(cbor.encode(-1e19), float64(-1e19))
assert.deepEqual(cbor.encode(-0), float64(-0))
assert.deepEqual(cbor.encode(1.5), float64(1.5))
assert.deepEqual(cbor.encode(0), Uint8Array.of(0x00))
assert.deepEqual(cbor.encode(2 ** 53), Uint8Array.of(0x1b, 0, 0x20, 0, 0, 0, 0, 0, 0))
assert.deepEqual(cbor.encode(-(2 ** 63)), Uint8Array.of(0x3b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff))
assert.equal(Object.is(cbor.decode(cbor.encode(-0)), -0), true)
assert.equal(cbor.decode(cbor.encode(2 ** 53)), 2n ** 53n)
assert.equal(cbor.decode(cbor.encode(7)), 7)
// One type for every int, for callers that want it.
const wide = new Cbor({ ints: "bigint" })
assert.equal(wide.decode(cbor.encode(7)), 7n)
assert.equal(wide.decode(cbor.encode(-7)), -7n)
assert.equal(wide.decode(cbor.encode(2 ** 53)), 2n ** 53n)
assert.deepEqual(wide.decode(cbor.encode({ list: [1, 2.5, "x"] })), { list: [1n, 2.5, "x"] })
globalThis.fetch = okFetch(() => ({ count: 3 }))
assert.equal(await new Wire({ url: "http://ints.invalid/growler", ints: "bigint" }).openCall(["count"]).value(), 3n)

// A response may nest deeper than a request. The decoder still has a bound.
const nest = (depth) => {
  const bytes = new Uint8Array(depth + 1).fill(0x81)
  bytes[depth] = 0x00
  return bytes
}
let unwrapped = cbor.decode(nest(100))
for (let i = 0; i < 100; i += 1) unwrapped = unwrapped[0]
assert.equal(unwrapped, 0)
assert.throws(() => cbor.decode(nest(1000)), /nesting/)

// A live call ends on close and on the caller's signal, and neither is an error.
const never = (init) => new ReadableStream({
  start(controller) {
    controller.enqueue(snapshotUtf8)
    init.signal.addEventListener("abort", () => controller.error(Object.assign(new Error("aborted"), { name: "AbortError" })))
  },
})
globalThis.fetch = async (_url, init) => ({ ok: true, status: 200, body: never(init) })
const closing = new Wire({ url: "http://live.invalid/growler" }).open(["text"], {}, { text: true })
assert.equal((await closing.snapshots.next()).value.seq, 1)
const pendingNext = closing.snapshots.next()
closing.close()
assert.deepEqual(await pendingNext, { value: undefined, done: true })
const stopper = new AbortController()
const signalled = new Wire({ url: "http://live.invalid/growler", signal: stopper.signal }).open(["text"], {}, { text: true })
assert.equal((await signalled.snapshots.next()).value.seq, 1)
const afterAbort = signalled.snapshots.next()
stopper.abort()
await assert.rejects(() => afterAbort, (error) => error.name === "AbortError")
// A ping is not a snapshot, and an error item is the last one.
const items = concatBytes(
  concatBytes(cbor.encode({ v: 1, id: "p", kind: "ping" }), cbor.encode({ v: 1, id: "p", status: "ok", seq: 1, data: { $root: {} } })),
  cbor.encode({ v: 1, id: "p", status: "error", seq: 2, error: { code: "unavailable", message: "server is stopping" } }),
)
globalThis.fetch = async () => ({ ok: true, status: 200, body: chunked(items, 7) })
const seen = []
for await (const item of new Wire({ url: "http://live.invalid/growler" }).open(["text"], {}, { text: true }).snapshots) {
  seen.push([item.status, item.seq])
}
assert.deepEqual(seen, [["ok", 1], ["error", 2]])

// ---- Reads merged into one POST ----
//
// A stand-in for the server. It answers a selection from a model the way the
// protocol says: aliases, windows, `$on`, variant paths, and a slot error for
// a node that is not `true` or a map with entries. `{ $variant }` in the
// model is a data enum value.
{
  const slot = (code, message) => ({ $error: { code, message } })
  const named = (node) => node !== true && Object.keys(node).some((key) => !key.startsWith("$"))
  function answer(value, node) {
    if (typeof value === "function") value = value(node === true ? {} : node.$args || {})
    if (value == null) return null
    if (!Array.isArray(value)) return answerOne(value, node)
    if (node !== true && node.$at != null) {
      return node.$at < value.length ? answerOne(value[node.$at], node) : slot("out_of_range", "index")
    }
    const window = node !== true && node.$slice ? value.slice(node.$slice[0], node.$slice[1]) : value
    return window.map((item) => answerOne(item, node))
  }
  function answerOne(value, node) {
    if (value == null || typeof value !== "object") return value
    if (typeof value.$variant !== "string") return named(node) ? members(value, node) : value
    const { $variant: tag, ...fields } = value
    if (node !== true && node.$on) {
      const branch = node.$on[tag]
      return { [tag]: branch && branch !== true ? members(fields, branch) : null }
    }
    if (!named(node)) return tag
    const out = {}
    for (const [key, sub] of Object.entries(node)) {
      if (key.startsWith("$")) continue
      const variant = sub !== true && sub.$field ? sub.$field : key
      out[key] = variant !== tag ? slot("conflict", "variant") : !named(sub) ? null : members(fields, sub)
    }
    return out
  }
  function members(value, node) {
    const out = {}
    for (const [key, sub] of Object.entries(node)) {
      if (key.startsWith("$")) continue
      if (sub !== true && (sub === null || typeof sub !== "object")) {
        out[key] = slot("bad_selection", "field selection must be true or a map")
      } else if (sub !== true && Object.keys(sub).length === 0) {
        out[key] = slot("bad_selection", "empty selection")
      } else if (sub !== true && sub.$on && named(sub)) {
        out[key] = slot("bad_selection", "$on and fields are mutually exclusive")
      } else {
        const name = sub !== true && sub.$field ? sub.$field : key
        out[key] = name in value ? answer(value[name], sub) : slot("bad_selection", "unknown field")
      }
    }
    return out
  }

  const sent = []
  let adds = 0
  const model = {
    flights: {
      a0: "a real member named like an alias",
      get: ({ id }) => ({
        ident: `UA${id}00`,
        pax: 100 + id,
        weather: { summary: "fog", windKt: 12 },
        phase: id === 1
          ? { $variant: "boarding", started: 5, stand: { code: "A12" } }
          : { $variant: "airborne", altitude: 35000 },
        crew: ["Ada", "Grace", "Margaret", "Katherine", "Joan"].map((name) => ({ name })),
      }),
    },
    pets: {
      add: ({ name }) => {
        adds += 1
        return { id: adds, name, state: { $variant: "resting", since: 9 } }
      },
    },
  }
  globalThis.fetch = async (_url, init) => {
    const request = cbor.decode(init.body)
    sent.push(request)
    const bytes = cbor.encode({ v: 1, id: request.id, status: "ok", data: { $root: members(model, request.$root) } })
    return { ok: true, status: 200, arrayBuffer: async () => bytes }
  }
  const merged = new Wire({ url: "http://merge.invalid/growler" })
  const flightOne = () => merged.openCall(["flights", "get"], { id: 1 })
  const settle = async (reads) => (await Promise.allSettled(reads)).map((result) => (
    result.status === "fulfilled" ? result.value : `${result.reason?.name}:${result.reason?.code}`
  ))

  // The tag of an enum and a field of one of its variants are two forms of one
  // field. They travel in one POST under two keys, in either order, and an
  // unrelated read of the same turn is not touched.
  for (const tagFirst of [true, false]) {
    sent.length = 0
    const tag = () => flightOne().field("phase").value()
    const started = () => flightOne().field("phase").variant("boarding").field("started").value()
    const reads = tagFirst ? [tag(), started()] : [started(), tag()]
    reads.push(merged.openCall(["flights", "get"], { id: 2 }).field("ident").value())
    const values = await settle(reads)
    assert.deepEqual(values, tagFirst ? ["boarding", 5, "UA200"] : [5, "boarding", "UA200"])
    assert.equal(sent.length, 1)
    const get = sent[0].$root.flights.get
    assert.deepEqual(tagFirst ? get.phase : get.a0, tagFirst ? true : { $field: "phase" })
    assert.equal((tagFirst ? get.a0 : get.phase).$on.boarding.started, true)
  }

  // Two fetches of one parent that call one method with different arguments.
  // Each receives its own call under the key it wrote, and nothing else.
  sent.length = 0
  const [idOne, idTwo] = await Promise.all([
    merged.openCall(["flights"]).fetch({ get: { $args: { id: 1 }, ident: true } }),
    merged.openCall(["flights"]).fetch({ get: { $args: { id: 2 }, ident: true } }),
  ])
  assert.deepEqual(idOne, { get: { ident: "UA100" } })
  assert.deepEqual(idTwo, { get: { ident: "UA200" } })
  assert.equal(sent.length, 1)
  assert.deepEqual(sent[0].$root.flights.a0, { $field: "get", $args: { id: 2 }, ident: true })

  // Two windows of one list.
  const [short, long] = await Promise.all([
    flightOne().fetch({ crew: { $slice: [0, 2], name: true } }),
    flightOne().fetch({ crew: { $slice: [0, 5], name: true } }),
  ])
  assert.deepEqual(short.crew.map((row) => row.name), ["Ada", "Grace"])
  assert.equal(long.crew.length, 5)

  // A struct selected whole and one of its fields, in either order. The whole
  // value is not narrowed to the projection.
  for (const wholeFirst of [true, false]) {
    const whole = () => flightOne().field("weather").value()
    const summary = () => flightOne().field("weather").field("summary").value()
    const values = await settle(wholeFirst ? [whole(), summary()] : [summary(), whole()])
    assert.deepEqual(values, wholeFirst ? [{ summary: "fog", windKt: 12 }, "fog"] : ["fog", { summary: "fog", windKt: 12 }])
  }

  // A fetch resolves with the selection it was given: not the union of every
  // read that shared its call, and not an object another read also holds.
  sent.length = 0
  const [narrow, wide, again] = await Promise.all([
    flightOne().fetch({ ident: true, weather: true }),
    flightOne().fetch({ pax: true, weather: true }),
    flightOne().fetch({ ident: true, weather: true }),
  ])
  assert.deepEqual(narrow, { ident: "UA100", weather: { summary: "fog", windKt: 12 } })
  assert.deepEqual(wide, { pax: 101, weather: { summary: "fog", windKt: 12 } })
  assert.deepEqual(again, narrow)
  assert.notEqual(again, narrow)
  assert.notEqual(again.weather, narrow.weather)
  assert.equal(sent.length, 1)
  assert.deepEqual(sent[0].$root.flights.get, { $args: { id: 1 }, ident: true, weather: true, pax: true })

  // A call that is already in the request under an alias is found again.
  sent.length = 0
  const idents = await Promise.all([1, 2, 2].map((id) => merged.openCall(["flights", "get"], { id }).field("ident").value()))
  assert.deepEqual(idents, ["UA100", "UA200", "UA200"])
  assert.deepEqual(Object.keys(sent[0].$root.flights), ["get", "a0"])

  // A member that is really named `a0` does not meet the alias `a0`.
  sent.length = 0
  const withAlias = await Promise.all([
    merged.openCall(["flights", "get"], { id: 1 }).field("ident").value(),
    merged.openCall(["flights", "get"], { id: 2 }).field("ident").value(),
    merged.openCall(["flights", "a0"]).value(),
  ])
  assert.deepEqual(withAlias, ["UA100", "UA200", "a real member named like an alias"])
  assert.equal(sent[0].$root.flights.a1.$field, "a0")

  // Arguments are compared by key. `{ a: undefined }` and `{ b: 1 }` are two calls.
  sent.length = 0
  await Promise.allSettled([
    merged.openCall(["flights", "get"], { a: undefined }).field("ident").value(),
    merged.openCall(["flights", "get"], { b: 1 }).field("ident").value(),
  ])
  assert.equal(Object.keys(sent[0].$root.flights).length, 2)

  // Reads of two variants of one enum share one `$on`. The read whose variant
  // is not the active one is `conflict`, and a fetch that did not list the
  // active variant gets its name and none of the fields another read selected.
  sent.length = 0
  const variants = await settle([
    flightOne().field("phase").variant("boarding").field("started").value(),
    flightOne().field("phase").variant("airborne").field("altitude").value(),
    flightOne().fetch({ phase: { $on: { airborne: { altitude: true } } } }),
    flightOne().fetch({ phase: { $on: { boarding: { stand: { code: true } } } } }),
  ])
  assert.deepEqual(variants, [5, "GrowlerError:conflict", { phase: { boarding: null } }, { phase: { boarding: { stand: { code: "A12" } } } }])
  assert.equal(sent.length, 1)
  assert.deepEqual(Object.keys(sent[0].$root.flights.get), ["$args", "phase"])
  assert.deepEqual(Object.keys(sent[0].$root.flights.get.phase.$on), ["boarding", "airborne"])
  // One variant read as its tag and by field cannot share a branch: variant keys have no alias.
  sent.length = 0
  const branchForms = await settle([
    flightOne().fetch({ phase: { $on: { boarding: true } } }),
    flightOne().fetch({ phase: { $on: { boarding: { started: true } } } }),
  ])
  assert.deepEqual(branchForms, [{ phase: { boarding: null } }, { phase: { boarding: { started: 5 } } }])
  assert.equal(sent[0].$root.flights.get.a0.$field, "phase")
  // `$on` next to a plain key is refused as a whole. That stays with the read
  // that wrote it, in either order: a clean `$on` of the same field keeps its node.
  for (const mixedFirst of [true, false]) {
    sent.length = 0
    const clean = () => flightOne().fetch({ phase: { $on: { boarding: { started: true } } } })
    const mixed = () => flightOne().fetch({ phase: { $on: { boarding: { started: true } }, boarding: true } })
    const [first, second] = await settle(mixedFirst ? [mixed(), clean()] : [clean(), mixed()])
    const refused = { phase: slot("bad_selection", "$on and fields are mutually exclusive") }
    assert.deepEqual(mixedFirst ? second : first, { phase: { boarding: { started: 5 } } })
    assert.deepEqual(mixedFirst ? first : second, refused)
    assert.equal(sent.length, 1)
    assert.deepEqual(Object.keys(sent[0].$root.flights.get), ["$args", "phase", "a0"])
  }

  // A selection the server refuses stays the mistake of the read that made it.
  for (const badFirst of [true, false]) {
    const good = () => flightOne().fetch({ ident: true, pax: true })
    const bad = () => flightOne().fetch({ ident: 5, pax: {} })
    const [first, second] = await Promise.all(badFirst ? [bad(), good()] : [good(), bad()])
    const refused = { ident: slot("bad_selection", "field selection must be true or a map"), pax: slot("bad_selection", "empty selection") }
    assert.deepEqual(badFirst ? second : first, { ident: "UA100", pax: 101 })
    assert.deepEqual(badFirst ? first : second, refused)
  }

  // Whatever reads share a turn, each resolves as it would have alone. Random
  // turns: selections that are whole, by field, by `$on` and by variant path,
  // aliases, windows, and nodes the server refuses.
  let seed = 0x9e3779b97f4a7c15n
  const next = (bound) => {
    seed ^= (seed << 13n) & 0xffffffffffffffffn
    seed ^= seed >> 7n
    seed ^= (seed << 17n) & 0xffffffffffffffffn
    return Number(seed % BigInt(bound))
  }
  const pick = (items) => items[next(items.length)]
  const struct = () => pick([true, { summary: true }, { s: { $field: "summary" }, windKt: true }, {}, 5])
  const boarding = () => pick([true, { started: true }, { stand: pick([true, { code: true }]) }])
  const phase = () => pick([
    true,
    { $on: { boarding: boarding() } },
    { $on: { boarding: boarding(), airborne: pick([true, { altitude: true }]) } },
    { $on: { airborne: { altitude: true } } },
    { $on: { boarding: boarding() }, boarding: true },
    { boarding: boarding(), airborne: true },
    { b: { $field: "boarding", started: true } },
  ])
  const crew = () => pick([{ $slice: [next(3), 2 + next(3)], name: true }, { $at: next(6), name: true }, { name: true }])
  const tree = () => {
    const out = {}
    if (next(2)) out.ident = pick([true, true, 5])
    if (next(2)) out[pick(["pax", "x", "a0"])] = pick([{ $field: "pax" }, { $field: "ident" }])
    if (next(2)) out.weather = struct()
    if (next(2)) out.phase = phase()
    if (next(2)) out.crew = crew()
    if (Object.keys(out).length === 0) out.ident = true
    return out
  }
  // One read, decided here, so that it can be started twice.
  const read = () => {
    const id = pick([1, 1, 2])
    const call = (wire) => wire.openCall(["flights", "get"], { id })
    const select = tree()
    const variant = pick(["boarding", "airborne"])
    const index = next(6)
    return pick([
      (wire) => call(wire).fetch(select),
      (wire) => call(wire).fetch(select),
      (wire) => wire.openCall(["flights"]).fetch({ get: { $args: { id }, ...select } }),
      (wire) => call(wire).field("ident").value(),
      (wire) => call(wire).field("weather").value(),
      (wire) => call(wire).field("weather").field("summary").value(),
      (wire) => call(wire).field("phase").value(),
      (wire) => call(wire).field("phase").variant(variant).value(),
      (wire) => call(wire).field("phase").variant(variant).field(variant === "boarding" ? "started" : "altitude").value(),
      (wire) => call(wire).field("phase").fetch(select.phase ?? true),
      (wire) => call(wire).field("crew").at(index).field("name").value(),
      (wire) => wire.openCall(["flights", "a0"]).value(),
    ])
  }
  for (let turn = 0; turn < 300; turn += 1) {
    const reads = Array.from({ length: 2 + next(4) }, read)
    sent.length = 0
    const together = await settle(reads.map((start) => start(merged)))
    assert.equal(sent.length, 1, `turn ${turn} is one POST`)
    for (const [index, start] of reads.entries()) {
      const [alone] = await settle([start(new Wire({ url: "http://alone.invalid/growler" }))])
      assert.deepEqual(together[index], alone, `turn ${turn}, read ${index}`)
    }
  }

  // A write is one call, however its reads are merged. Two forms of a field
  // beneath it get an alias beneath it, and the write runs once.
  sent.length = 0
  adds = 0
  const pen = merged.openCall(["pets", "add"], { name: "rex" }, { mutate: true })
  const penReads = await settle([
    pen.field("state").value(),
    pen.field("state").variant("resting").field("since").value(),
    pen.field("id").value(),
  ])
  assert.deepEqual(penReads, ["resting", 9, 1])
  assert.equal(sent.length, 1)
  assert.equal(adds, 1)
  assert.deepEqual(Object.keys(sent[0].$root.pets), ["add"])
  // The write itself read in two forms would need an alias of the write, which
  // is a second write. It is refused before anything is sent.
  sent.length = 0
  const cage = merged.openCall(["pets", "add"], { name: "tom" }, { mutate: true })
  const cageReads = await settle([cage.value(), cage.field("id").value()])
  assert.deepEqual(cageReads, ["GrowlerError:bad_selection", "GrowlerError:bad_selection"])
  assert.equal(sent.length, 0)
  assert.equal(adds, 1)
  // The same for a write that starts at a method of a value.
  const renamed = merged.openCall(["flights", "get"], { id: 1 }).method("rename", { to: "x" }, { mutate: true })
  const renameReads = await settle([renamed.value(), renamed.field("ident").value()])
  assert.deepEqual(renameReads, ["GrowlerError:bad_selection", "GrowlerError:bad_selection"])
  assert.equal(sent.length, 0)
}

console.log("ok")
