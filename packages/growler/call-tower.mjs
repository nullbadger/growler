import { Wire } from "./src/client.js"

const url = process.env.GROWLER_URL
if (!url) {
  console.error("GROWLER_URL is required")
  process.exit(1)
}

const wire = new Wire({ url, headers: { "x-api-key": "example" } })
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
console.log(ua100.ident)
