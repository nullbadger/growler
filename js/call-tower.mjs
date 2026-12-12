import assert from "node:assert/strict"
import { Wire } from "./client.js"

const url = process.env.GROWLER_URL
if (!url) {
  console.error("GROWLER_URL is required")
  process.exit(1)
}

let posts = 0
const wire = new Wire({ url, timeoutMs: 5000, headers() {
  posts++
  return { "x-api-key": "example" }
} })
const phase = {
  $on: {
    scheduled: { departs: true },
    boarding: { stand: { code: true, airport: { code: true } }, started: true },
    airborne: { altitude: true, position: true },
    diverted: { to: { code: true, city: true }, reason: true },
    arrived: { actual: true },
  },
}
const board = await wire.openCall(["desk", "board"]).field("open").fetch({
  ident: true,
  phase,
  origin: { code: true, weather: true },
  aircraft: { tail: true, type: true },
})
const [first, second] = await Promise.all([
  wire.openCall(["flights", "get"], { id: 1 }).field("ident").value(),
  wire.openCall(["flights", "get"], { id: 2 }).field("ident").value(),
])
const detail = await wire.openCall(["flights", "get"], { id: 1 }).fetch({
  ident: true,
  plan: true,
  manifest: true,
})
const ua100 = (board || []).find((flight) => flight.ident === "UA100")
const ua200 = (board || []).find((flight) => flight.ident === "UA200")
const ua500 = (board || []).find((flight) => flight.ident === "UA500")
const ok = ua100?.phase?.boarding?.stand?.code === "A12"
  && ua100?.origin?.weather?.summary === "fog"
  && ua100?.aircraft?.type?.name === "A320"
  && ua200?.phase?.airborne?.altitude === 35000
  && ua200?.phase?.airborne?.position?.lat === 41.5
  && ua500?.phase?.diverted?.to?.city === "Denver"
  && first === "UA100"
  && second === "UA200"
  && detail?.plan instanceof Uint8Array
  && detail.plan.byteLength === 9
  && detail?.manifest?.$error?.code === "forbidden"
if (!ok) {
  console.error(JSON.stringify({ board, first, second, detail }, (_, value) => (
    value instanceof Uint8Array ? { bytes: value.byteLength } : value
  )))
  process.exit(1)
}
// The oracle is the same Rust server answering each read on its own. Compare
// both orders, including rejected leaf reads and errors inside a projection.
const flight = (id = 1) => wire.openCall(["flights", "get"], { id })
const open = () => wire.openCall(["desk", "board"]).field("open")
const reads = [
  () => flight().field("phase").value(),
  () => flight().field("phase").variant("boarding").field("started").value(),
  () => flight().field("phase").variant("airborne").field("altitude").value(),
  () => flight().fetch({ phase: { $on: { boarding: true } } }),
  () => flight().fetch({ phase: { $on: { boarding: { started: true } } } }),
  () => flight().fetch({ phase: { $on: { airborne: { altitude: true } } } }),
  () => flight().fetch({ phase: { $on: { boarding: true }, boarding: true } }),
  () => flight().fetch({ a0: { $field: "ident" }, plan: true }),
  () => flight().fetch({ ident: true, manifest: true, missing: true }),
  () => flight().field("manifest").value(),
  () => flight(2).field("ident").value(),
  () => flight(999).field("ident").value(),
  () => flight("1").field("ident").value(),
  () => open().at(0).field("ident").value(),
  () => open().at(99).field("ident").value(),
  () => open().slice(0, 2).fetch({ ident: true }),
  () => open().slice(1, 3).fetch({ phase: true }),
]
const observe = async (read) => {
  try { return { value: await read() } }
  catch (error) {
    assert.equal(error.name, "GrowlerError")
    return { code: error.code, message: error.message, details: error.details }
  }
}
const alone = []
for (const read of reads) alone.push(await observe(read))
assert.deepEqual(alone.filter((r) => r.code).map((r) => r.code),
  ["conflict", "forbidden", "not_found", "bad_request", "out_of_range"])
for (const order of [reads, [...reads].reverse()]) {
  const before = posts
  const together = await Promise.all(order.map(observe))
  assert.equal(posts - before, 1)
  assert.deepEqual(together, order === reads ? alone : [...alone].reverse())
}

if (process.env.GROWLER_TEST_WRITES === "1") {
  const input = { flightId: 1, minutes: 7, note: "replay" }
  const delay = () => wire.openCall(["desk", "fileDelay"], { input }, { mutate: true })
  const submit = (call) => Promise.all([call.field("ident").value(), call.field("slipped").value()])
  const write = delay()
  const before = posts
  assert.deepEqual(await submit(write), ["UA100", 7])
  assert.deepEqual(await submit(write), ["UA100", 7])
  await assert.rejects(write.field("slipped").value(), { code: "conflict" })
  assert.equal(posts - before, 2)
  assert.equal(await flight().field("slipped").value(), 7)
  assert.deepEqual(await submit(delay()), ["UA100", 14])
}
console.log(ua100.ident)
