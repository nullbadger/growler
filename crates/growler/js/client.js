// The Growler runtime client. One ES module, no dependencies.
// Browser and Node. Uses global fetch. No Node builtins.

// A failed call or a failed slot. `code` is one of the protocol error codes.
export class GrowlerError extends Error {
  constructor(error) {
    super(error?.message || "growler error")
    this.name = "GrowlerError"
    this.code = error?.code || "internal"
    this.details = error?.details
  }
}

// An envelope failure with one of these codes can be caused by putting
// several reads into one POST. Each read is then sent again on its own.
const SPLIT_ON = new Set(["bad_selection", "too_large"])

export class Wire {
  // options:
  //   url          the protocol endpoint
  //   headers      a header map, or a function that returns one (may be async)
  //   credentials  passed to fetch
  //   timeoutMs    aborts a unary POST; the call rejects with code "timeout"
  //   signal       aborts unary POSTs and live calls
  //   maxBytes     largest response the client reads (default 8 MiB)
  //   ints         "auto" (default): an int is a number when it is safe and a
  //                bigint otherwise. "bigint": every int is a bigint.
  constructor(options) {
    if (!options || typeof options.url !== "string" || options.url.length === 0) {
      throw new Error("Wire requires a url")
    }
    this.url = options.url
    this.headers = options.headers || {}
    this.credentials = options.credentials
    this.cbor = new Cbor({ ints: options.ints })
    this.pending = []
    this.scheduled = null
    this.maxBytes = Number.isSafeInteger(options.maxBytes) && options.maxBytes > 0
      ? options.maxBytes
      : 8 * 1024 * 1024
    this.timeoutMs = Number.isSafeInteger(options.timeoutMs) && options.timeoutMs > 0
      ? options.timeoutMs
      : 0
    this.signal = options.signal || null
  }

  // Start a call at `$root`. `path` is the method, or the way to it through
  // compartment objects: `["pets", "get"]`.
  //
  // `{ mutate: true }` marks a write. The call and everything derived from it
  // share one idempotency key, so the write is sent once however many of its
  // fields are read. Pass `idempotency` to choose the key.
  openCall(path, args, options) {
    return new Call(
      this,
      Array.isArray(path) ? path : [path],
      args || {},
      newOrigin(options, 0),
      [],
      null,
      null,
    )
  }

  call(path, args, select, options, steps, at, slice) {
    const names = Array.isArray(path) ? path : [path]
    return new Promise((resolve, reject) => {
      this.pending.push({
        names,
        args: args || {},
        select: select || null,
        steps: steps || null,
        at: at ?? null,
        slice: slice || null,
        leaf: Boolean(options?.leaf),
        origin: options?.origin || READ,
        resolve,
        reject,
      })
      if (!this.scheduled) {
        this.scheduled = Promise.resolve().then(() => this.flush())
      }
    })
  }

  async flush() {
    const batch = this.pending
    this.pending = []
    this.scheduled = null
    const reads = batch.filter((job) => !job.origin.mutate)
    // One POST per write. Every read of one write call travels with it.
    const writes = new Map()
    for (const job of batch) {
      if (!job.origin.mutate) continue
      if (!writes.has(job.origin)) writes.set(job.origin, [])
      writes.get(job.origin).push(job)
    }
    if (reads.length) await this.dispatch(reads, null)
    for (const [origin, jobs] of writes) await this.dispatch(jobs, origin)
  }

  async dispatch(accepted, origin) {
    if (accepted.length === 0) return
    try {
      const root = {}
      for (const job of accepted) job.plan = join(root, job.names[0], selectionOf(job))
      if (origin) {
        // Every read of a write must reach the same call. An alias of the
        // write would be a second write.
        const write = planAt(accepted[0], origin.depth)
        for (const job of accepted) {
          const plan = planAt(job, origin.depth)
          if (!write || !plan || plan.at !== write.at || plan.key !== write.key) {
            throw new GrowlerError({
              code: "bad_selection",
              message: "this write is read in two forms in one turn, whole and by field; read it with one fetch(select)",
            })
          }
        }
        // The key names one submission: this selection. The server answers
        // the same key with another selection with `conflict`, and if it has
        // forgotten the key it would run the write a second time. So it is
        // refused here, before anything is sent.
        const sent = hex(this.cbor.encode(root))
        if (origin.sent && origin.sent !== sent) {
          throw new GrowlerError({
            code: "conflict",
            message: "this write was already sent with another selection; read its fields in one turn or with one fetch(select)",
          })
        }
        origin.sent = sent
      }
      const decoded = await this.post(root, origin ? origin.key : null)
      if (decoded?.status === "error") {
        throw new GrowlerError(decoded.error || { code: "internal", message: "call failed" })
      }
      const data = own(decoded?.data, "$root")
      // The whole answer can fail after the call ran: `$root` is then the error.
      const whole = slotError(data)
      if (!whole || !this.shared(accepted, origin, whole.code)) {
        for (const job of accepted) {
          try {
            // What this read would have received had it been sent alone.
            const mine = shape(data, { fields: [[job.names[0], job.plan]], on: null })
            const methodNode = readPath(mine, job.names, job.leaf)
            job.resolve(readSteps(methodNode, job.steps || [], job.leaf))
          } catch (error) {
            job.reject(error)
          }
        }
        return
      }
    } catch (error) {
      if (!this.shared(accepted, origin, error?.code)) {
        for (const job of accepted) job.reject(error)
        return
      }
    }
    await Promise.all(accepted.map((job) => this.dispatch([job], null)))
  }

  // Reads that only shared a POST do not share its failure: the selection may
  // have been too costly or too large only in combination. Each is sent again
  // on its own. A write is never sent again here.
  shared(accepted, origin, code) {
    return !origin && accepted.length > 1 && SPLIT_ON.has(code)
  }

  // Open a live call. Returns `{ snapshots, close }`: an async iterator of
  // response envelopes and the way to end it. The `signal` of the wire also
  // ends it. `timeoutMs` does not apply: a live call stays open.
  open(path, args, select) {
    const names = Array.isArray(path) ? path : [path]
    const controller = new AbortController()
    const wire = this
    let closed = false
    if (this.signal?.aborted) controller.abort()
    else this.signal?.addEventListener("abort", () => controller.abort(), { once: true })
    const snapshots = (async function* () {
      try {
        const root = {}
        const leaf = select ? { $args: args || {}, ...select } : { $args: args || {} }
        place(root, names, leaf)
        const extra = typeof wire.headers === "function" ? await wire.headers() : wire.headers
        const init = {
          method: "POST",
          cache: "no-store",
          signal: controller.signal,
          headers: { "content-type": "application/cbor", ...extra },
          body: wire.cbor.encode({ v: 1, id: randomId(), live: true, $root: root }),
        }
        if (wire.credentials) init.credentials = wire.credentials
        const response = await fetch(wire.url, init)
        if (!response.ok || !response.body) {
          throw await errorFrom(wire, response)
        }
        const reader = response.body.getReader()
        let buffer = new Uint8Array(0)
        while (true) {
          const chunk = await reader.read()
          if (chunk.value) buffer = concatBytes(buffer, chunk.value)
          while (buffer.length > 0) {
            const decoded = wire.cbor.decodeOne(buffer)
            if (decoded.incomplete) break
            buffer = buffer.subarray(decoded.used)
            if (own(decoded.value, "kind") === "ping") continue
            if (!decoded.value || typeof decoded.value !== "object" || own(decoded.value, "v") == null) {
              throw new GrowlerError({ code: "bad_request", message: "live item is not an envelope" })
            }
            yield decoded.value
            if (own(decoded.value, "status") === "error") return
          }
          // What is left is one unfinished item. No item may be larger than the cap.
          if (buffer.length > wire.maxBytes) {
            throw new GrowlerError({ code: "too_large", message: "response is too large" })
          }
          if (chunk.done) {
            if (buffer.length > 0) {
              throw new GrowlerError({ code: "bad_request", message: "truncated live item" })
            }
            break
          }
        }
      } catch (error) {
        // `close()` is how a subscription ends. It is not a failure.
        if (closed) return
        throw error
      } finally {
        controller.abort()
      }
    })()
    return {
      snapshots,
      close() {
        closed = true
        controller.abort()
      },
    }
  }

  async post(root, idempotency) {
    const envelope = {
      v: 1,
      id: randomId(),
      $root: root,
    }
    if (idempotency) envelope.idempotency = idempotency
    const body = this.cbor.encode(envelope)
    const extra = typeof this.headers === "function" ? await this.headers() : this.headers
    const controller = new AbortController()
    let timedOut = false
    const timer = this.timeoutMs > 0
      ? setTimeout(() => {
        timedOut = true
        controller.abort()
      }, this.timeoutMs)
      : null
    const upstream = this.signal
    const onAbort = () => controller.abort()
    if (upstream) {
      if (upstream.aborted) controller.abort()
      else upstream.addEventListener("abort", onAbort)
    }
    const init = {
      method: "POST",
      cache: "no-store",
      signal: controller.signal,
      headers: {
        "content-type": "application/cbor",
        ...extra,
      },
      body,
    }
    if (this.credentials) init.credentials = this.credentials
    try {
      const response = await fetch(this.url, init)
      if (!response.ok) throw await errorFrom(this, response)
      rejectOversized(response, this.maxBytes)
      const decoded = this.cbor.decode(await readCapped(response, this.maxBytes))
      return decoded
    } catch (error) {
      // The client gave up. Whether the server ran the call is not known.
      if (timedOut) throw new GrowlerError({ code: "timeout", message: "client timeout" })
      throw error
    } finally {
      if (timer) clearTimeout(timer)
      if (upstream) upstream.removeEventListener("abort", onAbort)
    }
  }
}

// What a read carries instead of a write's origin.
const READ = Object.freeze({ mutate: false, key: null, sent: null, depth: 0 })

// One write submission: its key, the selection it was sent with, and how
// many steps below the method of its call the write itself is.
function newOrigin(options, depth) {
  if (!options?.mutate) return READ
  return { mutate: true, key: options.idempotency || null, sent: null, depth }
}

// A property the server sent, never one inherited from Object.prototype.
function own(slot, key) {
  if (slot == null || typeof slot !== "object") return undefined
  return Object.prototype.hasOwnProperty.call(slot, key) ? slot[key] : undefined
}

function slotError(slot) {
  const error = own(slot, "$error")
  return error && typeof error === "object" ? error : null
}

function hex(bytes) {
  let out = ""
  for (const byte of bytes) out += byte.toString(16).padStart(2, "0")
  return out
}

async function errorFrom(wire, response) {
  let decoded = null
  try {
    decoded = wire.cbor.decode(await readCapped(response, wire.maxBytes))
  } catch {
    decoded = null
  }
  const error = own(decoded, "error")
  if (error && typeof error === "object") {
    return new GrowlerError({
      code: own(error, "code") || httpCode(response.status),
      message: own(error, "message") || `HTTP ${response.status}`,
      details: own(error, "details"),
    })
  }
  return new GrowlerError({ code: httpCode(response.status), message: `HTTP ${response.status}` })
}

function rejectOversized(response, maxBytes) {
  const declared = Number(response.headers?.get?.("content-length"))
  if (Number.isFinite(declared) && declared > maxBytes) {
    throw new GrowlerError({ code: "too_large", message: "response is too large" })
  }
}

async function readCapped(response, maxBytes) {
  if (!response.body?.getReader) {
    const bytes = new Uint8Array(await response.arrayBuffer())
    if (bytes.length > maxBytes) {
      throw new GrowlerError({ code: "too_large", message: "response is too large" })
    }
    return bytes
  }
  const reader = response.body.getReader()
  let buffer = new Uint8Array(0)
  while (true) {
    const chunk = await reader.read()
    if (chunk.value) {
      if (buffer.length + chunk.value.length > maxBytes) {
        throw new GrowlerError({ code: "too_large", message: "response is too large" })
      }
      buffer = concatBytes(buffer, chunk.value)
    }
    if (chunk.done) return buffer
  }
}

// ---- The reads of one POST ----
//
// Every read brings a selection tree of its own. `join` adds one node of it
// to the request and answers with a plan: under which key this read finds
// its answer, and which keys beneath that are its own. Two reads share a
// request node only when they make the same call (target, arguments, window)
// in the same form (`true`, named fields, or `$on`). Otherwise the later
// read gets an alias. `shape` then cuts the answer down to the selection the
// read made, so no read changes what another read receives.

function isMap(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value) && !(value instanceof Uint8Array)
}

function hasOwn(map, key) {
  return Object.prototype.hasOwnProperty.call(map, key)
}

// Set an own property, also for a key like `__proto__`.
function put(map, key, value) {
  Object.defineProperty(map, key, { value, enumerable: true, writable: true, configurable: true })
}

// The selection one read makes under `$root`: the way to its method, the
// call, its steps, and what it selects at the end.
function selectionOf(job) {
  const steps = job.steps || []
  let inner = job.select
  for (let i = steps.length - 1; i >= 0; i -= 1) {
    const node = stepNode(steps[i], inner)
    inner = {}
    put(inner, steps[i].name, node)
  }
  let node = { $args: job.args }
  if (job.at != null) node.$at = job.at
  if (job.slice) node.$slice = job.slice
  if (inner && inner !== true) {
    for (const key of Object.keys(inner)) put(node, key, inner[key])
  }
  for (let i = job.names.length - 1; i > 0; i -= 1) {
    const outer = {}
    put(outer, job.names[i], node)
    node = outer
  }
  return node
}

// The node of one step: its operators, and beneath them `inner`, the rest of
// the read. A `variant` step puts `inner` into that branch of `$on`.
function stepNode(step, inner) {
  const node = {}
  if (step.args) node.$args = step.args
  if (step.at != null) node.$at = step.at
  if (step.slice) node.$slice = step.slice
  if (step.variant) {
    node.$on = {}
    put(node.$on, step.variant, inner == null || inner === true ? true : inner)
    return node
  }
  if (inner == null) return node
  if (inner === true) return Object.keys(node).length ? node : true
  for (const key of Object.keys(inner)) put(node, key, inner[key])
  return node
}

// What makes a node a call of its own: arguments, window, and any other `$`
// key. `$field` names the target and a `$on` map is joined branch by branch,
// so neither is part of it. No arguments and `{}` are the same.
function operators(node) {
  const out = { $args: {} }
  if (!isMap(node)) return out
  for (const key of Object.keys(node)) {
    if (!key.startsWith("$") || key === "$field") continue
    if (key === "$on" && isMap(node.$on)) continue
    if (key === "$args" && node.$args == null) continue
    out[key] = node[key]
  }
  return out
}

// `true` and a map of operators are the whole value. A map with keys names
// fields, a map with `$on` selects by variant. `{}` and anything that is
// neither `true` nor a map are what the server refuses.
function formOf(node) {
  if (node === true) return "whole"
  if (!isMap(node)) return "odd"
  const keys = Object.keys(node)
  if (keys.length === 0) return "empty"
  const named = keys.some((key) => !key.startsWith("$"))
  // `$on` next to plain keys is refused as a whole. It shares a node only
  // with a read that makes the same mistake.
  if (isMap(node.$on)) return named ? "odd" : "on"
  return named ? "fields" : "whole"
}

// The schema member a node selects: `$field`, or the key it is under.
function targetOf(node, key) {
  return isMap(node) && typeof node.$field === "string" ? node.$field : key
}

// True when a read may share the request node another read placed.
function fits(existing, incoming) {
  const form = formOf(existing)
  if (form !== formOf(incoming)) return false
  if (form === "odd") return sameValue(existing, incoming)
  if (!sameValue(operators(existing), operators(incoming))) return false
  if (form !== "on") return true
  // A variant key cannot be aliased. A branch both reads name must have one form.
  return Object.keys(incoming.$on).every((variant) => !hasOwn(existing.$on, variant)
    || (selectsFields(existing.$on[variant]) && selectsFields(incoming.$on[variant]))
    || sameValue(existing.$on[variant], incoming.$on[variant]))
}

// The body of a `$on` branch that names fields, and nothing else.
function selectsFields(body) {
  if (!isMap(body)) return false
  const keys = Object.keys(body)
  return keys.length > 0 && keys.every((key) => !key.startsWith("$"))
}

// Why the server refuses a node that is not `true` or a map with entries.
function refusalOf(node) {
  if (node === true) return null
  if (!isMap(node)) return "field selection must be true or a map"
  return Object.keys(node).length === 0 ? "empty selection" : null
}

// The request node for `node` before its fields are joined in: its operators,
// and `$field` when it goes under an alias.
function shell(node, alias) {
  if (!isMap(node)) return alias === null ? node : { $field: alias }
  const out = {}
  if (alias !== null) out.$field = alias
  for (const key of Object.keys(node)) {
    if (!key.startsWith("$") || (key === "$field" && alias !== null)) continue
    out[key] = key === "$on" && isMap(node.$on) ? {} : node[key]
  }
  return out
}

// Add `node`, which one read selects under `name`, to the request map
// `parent`. Returns the plan of that read for it.
function join(parent, name, node) {
  if (!hasOwn(parent, name)) {
    put(parent, name, shell(node, null))
    return fill(parent, name, node)
  }
  const target = targetOf(node, name)
  const home = [name, ...Object.keys(parent)].find((key) => !key.startsWith("$")
    && targetOf(parent[key], key) === target && fits(parent[key], node))
  if (home !== undefined) return fill(parent, home, node)
  // The key holds another call or another form. An alias is a map, and a
  // valid one, so a node the server refuses cannot be sent under one: this
  // read gets the refusal here.
  const refused = refusalOf(node)
  if (refused) return { at: parent, key: null, fields: null, on: null, refused }
  const alias = nextAlias(parent)
  put(parent, alias, shell(node, target))
  return fill(parent, alias, node)
}

// Join what `node` selects into the request node at `parent[key]`.
function fill(parent, key, node) {
  const plan = { at: parent, key, fields: null, on: null, refused: null }
  const home = parent[key]
  if (!isMap(node) || !isMap(home)) return plan
  if (isMap(node.$on) && isMap(home.$on)) {
    plan.on = new Map()
    for (const variant of Object.keys(node.$on)) {
      plan.on.set(variant, joinBranch(home.$on, variant, node.$on[variant]))
    }
  }
  for (const name of Object.keys(node)) {
    if (name.startsWith("$")) continue
    if (!plan.fields) plan.fields = []
    plan.fields.push([name, join(home, name, node[name])])
  }
  return plan
}

function joinBranch(on, variant, body) {
  const branch = { fields: null, on: null }
  if (!selectsFields(body)) {
    // `true`, or something the server refuses. It is sent as it is.
    if (!hasOwn(on, variant)) put(on, variant, body)
    return branch
  }
  if (!hasOwn(on, variant)) put(on, variant, {})
  branch.fields = Object.keys(body).map((name) => [name, join(on[variant], name, body[name])])
  return branch
}

// The plan of the node `depth` steps below the method of a read. Down to
// there a read is a chain: every node has one child.
function planAt(job, depth) {
  let plan = job.plan
  for (let i = 1; plan && i < job.names.length; i += 1) plan = plan.fields?.[0]?.[1]
  for (let i = 0; plan && i < depth; i += 1) {
    const above = i > 0 ? job.steps[i - 1].variant : null
    plan = (above ? plan.on?.get(above) : plan)?.fields?.[0]?.[1]
  }
  return plan || null
}

// Cut `value`, the answer under a request key, down to what one read
// selected there. The result shares nothing with the answer of another read.
function shape(value, plan) {
  if (value == null) return value
  if (Array.isArray(value)) return value.map((item) => shape(item, plan))
  if (!isMap(value) || slotError(value)) return copy(value)
  if (plan.on) return shapeOn(value, plan)
  if (plan.fields) return shapeFields(value, plan.fields)
  return copy(value)
}

function shapeFields(value, fields) {
  const out = {}
  for (const [name, plan] of fields) {
    if (plan.refused) put(out, name, { $error: { code: "bad_selection", message: plan.refused } })
    else if (hasOwn(value, plan.key)) put(out, name, shape(value[plan.key], plan))
  }
  return out
}

function shapeOn(value, plan) {
  const out = {}
  for (const key of Object.keys(value)) {
    const branch = plan.on.get(key)
    if (branch) put(out, key, branch.fields ? shape(value[key], branch) : copy(value[key]))
    // Not a branch of this read and not an error: the active variant, as the
    // server names it to a read that did not list it.
    else if (!slotError(value[key])) put(out, key, null)
  }
  return out
}

function copy(value) {
  if (Array.isArray(value)) return value.map(copy)
  if (value instanceof Uint8Array) return value.slice()
  if (value === null || typeof value !== "object") return value
  const out = {}
  for (const key of Object.keys(value)) put(out, key, copy(value[key]))
  return out
}

function sameValue(left, right) {
  if (typeof left === "bigint" || typeof right === "bigint") {
    return typeof left === "bigint" && typeof right === "bigint" && left === right
  }
  if (left instanceof Uint8Array || right instanceof Uint8Array) {
    if (!(left instanceof Uint8Array) || !(right instanceof Uint8Array) || left.length !== right.length) return false
    for (let i = 0; i < left.length; i += 1) {
      if (left[i] !== right[i]) return false
    }
    return true
  }
  if (Array.isArray(left) || Array.isArray(right)) {
    if (!Array.isArray(left) || !Array.isArray(right) || left.length !== right.length) return false
    for (let i = 0; i < left.length; i += 1) {
      if (!sameValue(left[i], right[i])) return false
    }
    return true
  }
  if (left && right && typeof left === "object" && typeof right === "object") {
    const leftKeys = Object.keys(left)
    const rightKeys = Object.keys(right)
    if (leftKeys.length !== rightKeys.length) return false
    return leftKeys.every((key) => hasOwn(right, key) && sameValue(left[key], right[key]))
  }
  return Object.is(left, right)
}

function nextAlias(cursor) {
  let index = 0
  while (Object.prototype.hasOwnProperty.call(cursor, `a${index}`)) index += 1
  return `a${index}`
}

function place(root, names, leaf) {
  let cursor = root
  for (let i = 0; i < names.length - 1; i += 1) {
    cursor[names[i]] = cursor[names[i]] || {}
    cursor = cursor[names[i]]
  }
  const leafName = names[names.length - 1]
  cursor[leafName] = mergeNode(cursor[leafName], leaf)
}

function mergeNode(existing, next) {
  if (!existing || typeof existing !== "object") return next
  return { ...existing, ...next }
}

function concatBytes(left, right) {
  const out = new Uint8Array(left.length + right.length)
  out.set(left, 0)
  out.set(right, left.length)
  return out
}

// The way down to the method node. An error or a null on the way is the answer.
function readPath(root, names, leaf) {
  let slot = root
  for (const name of names) {
    if (slot == null) {
      if (leaf) throw new GrowlerError({ code: "not_found", message: "null" })
      return null
    }
    const error = slotError(slot)
    if (error) {
      if (leaf) throw new GrowlerError(error)
      return slot
    }
    slot = own(slot, name)
  }
  return slot === undefined ? null : slot
}

// A call under construction. Nothing is sent until `value()`, `fetch()`,
// `read()`, or `live()`.
export class Call {
  constructor(wire, names, args, origin, steps, index, window) {
    this.wire = wire
    this.names = names
    this.args = args
    this.origin = origin
    this.steps = steps
    this.index = index
    this.window = window
  }

  field(name) {
    return new Call(this.wire, this.names, this.args, this.origin, this.steps.concat([{ name }]), this.index, this.window)
  }

  // Step into one variant of a data enum. Another variant rejects a leaf with `conflict`.
  variant(name) {
    const steps = this.steps.slice()
    if (steps.length === 0) return this
    const last = { ...steps[steps.length - 1], variant: name }
    steps[steps.length - 1] = last
    return new Call(this.wire, this.names, this.args, this.origin, steps, this.index, this.window)
  }

  at(index) {
    if (this.steps.length === 0) {
      return new Call(this.wire, this.names, this.args, this.origin, this.steps, index, null)
    }
    const steps = this.steps.slice()
    steps[steps.length - 1] = { ...steps[steps.length - 1], at: index }
    return new Call(this.wire, this.names, this.args, this.origin, steps, this.index, this.window)
  }

  slice(start, end) {
    const window = [start, end]
    if (this.steps.length === 0) {
      return new Call(this.wire, this.names, this.args, this.origin, this.steps, null, window)
    }
    const steps = this.steps.slice()
    steps[steps.length - 1] = { ...steps[steps.length - 1], slice: window }
    return new Call(this.wire, this.names, this.args, this.origin, steps, this.index, this.window)
  }

  // A method on the value so far. `{ mutate: true }` starts a write of its
  // own: that call and what is derived from it share a new idempotency key.
  method(name, args, options) {
    const origin = options?.mutate ? newOrigin(options, this.steps.length + 1) : this.origin
    return new Call(this.wire, this.names, this.args, origin, this.steps.concat([{ name, args: args || {} }]), this.index, this.window)
  }

  // The value at this path. Rejects when the slot, or anything above it, is an error or null.
  value() {
    return this.fetch(true, true)
  }

  // The selected tree at this path. Slot errors stay in the tree as `{ $error }`.
  fetch(select, leaf) {
    if (this.origin.mutate && !this.origin.key) this.origin.key = randomId()
    return this.wire.call(
      this.names,
      this.args,
      select,
      { leaf: Boolean(leaf), origin: this.origin },
      this.steps,
      this.index,
      this.window,
    )
  }

  // `fetch` with the selection written as property reads:
  // `call.read((flight) => { flight.ident; flight.origin.code })`.
  async read(visit) {
    const paths = []
    visit(recordProxy([], paths))
    return this.fetch(selectionFrom(paths))
  }

  live(select) {
    const tree = this.selection(select)
    return this.wire.open(this.names, this.args, tree === true ? null : tree)
  }

  selection(tail) {
    let inner = this.steps.length === 0 ? tail : buildSelect(this.steps, tail)
    if (this.index == null && !this.window) return inner
    if (inner === true) inner = {}
    const out = { ...inner }
    if (this.index != null) out.$at = this.index
    if (this.window) out.$slice = this.window
    return out
  }
}

function recordProxy(path, paths) {
  return new Proxy(function () {}, {
    get(_target, key) {
      if (typeof key !== "string" || key === "then") return undefined
      const next = path.concat(key)
      paths.push(next)
      return recordProxy(next, paths)
    },
  })
}

function selectionFrom(paths) {
  const root = {}
  for (const path of paths) {
    let cursor = root
    for (let i = 0; i < path.length; i += 1) {
      const key = path[i]
      const last = i === path.length - 1
      if (last) {
        if (cursor[key] === undefined) cursor[key] = true
      } else if (!cursor[key] || cursor[key] === true) {
        cursor[key] = {}
      }
      cursor = cursor[key]
    }
  }
  return root
}

function buildSelect(steps, tail) {
  let node = tail
  for (let i = steps.length - 1; i >= 0; i -= 1) node = wrapStep(steps[i], node)
  return node
}

function wrapStep(step, inner) {
  const ops = {}
  if (step.args) ops.$args = step.args
  if (step.at != null) ops.$at = step.at
  if (step.slice) ops.$slice = step.slice
  if (step.variant) {
    ops.$on = { [step.variant]: inner === true ? true : inner }
    return { [step.name]: ops }
  }
  if (inner === true && Object.keys(ops).length === 0) return { [step.name]: true }
  if (inner === true) return { [step.name]: ops }
  return { [step.name]: { ...ops, ...(inner || {}) } }
}

function readSteps(root, steps, leaf) {
  const missing = () => {
    if (leaf) throw new GrowlerError({ code: "not_found", message: "null" })
    return null
  }
  let slot = root
  for (const step of steps) {
    if (slot == null) return missing()
    const error = slotError(slot)
    if (error) {
      if (leaf) throw new GrowlerError(error)
      return slot
    }
    slot = own(slot, step.name)
    if (!step.variant) continue
    if (slot == null) return missing()
    const inner = slotError(slot)
    if (inner) {
      if (leaf) throw new GrowlerError(inner)
      return slot
    }
    if (typeof slot !== "object" || !Object.prototype.hasOwnProperty.call(slot, step.variant)) {
      if (leaf) throw new GrowlerError({ code: "conflict", message: step.variant })
      return slot
    }
    slot = slot[step.variant]
  }
  if (slot == null) return missing()
  const error = slotError(slot)
  if (leaf && error) throw new GrowlerError(error)
  return slot
}

function httpCode(status) {
  if (status === 401) return "unauthorized"
  if (status === 403) return "forbidden"
  if (status === 404) return "not_found"
  if (status === 409) return "conflict"
  if (status === 413) return "too_large"
  if (status === 429) return "rate_limited"
  if (status === 500) return "internal"
  if (status === 503) return "unavailable"
  if (status === 504) return "timeout"
  return "bad_request"
}

function randomId() {
  const bytes = new Uint8Array(8)
  if (globalThis.crypto?.getRandomValues) {
    globalThis.crypto.getRandomValues(bytes)
  } else {
    for (let i = 0; i < bytes.length; i += 1) bytes[i] = Math.floor(Math.random() * 256)
  }
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")
}

// The CBOR subset of the protocol: text keys, definite lengths, no tags.
export class Cbor {
  // options.ints: "auto" (default) or "bigint".
  constructor(options) {
    this.bigints = options?.ints === "bigint"
  }

  encode(value) {
    const out = []
    this.write(out, value)
    return new Uint8Array(out)
  }

  decode(bytes) {
    const decoded = this.decodeOne(bytes)
    if (decoded.incomplete) throw new Error("truncated CBOR")
    if (decoded.used !== bytes.length) {
      throw new Error("trailing bytes after CBOR value")
    }
    return decoded.value
  }

  decodeOne(bytes) {
    const reader = new Reader(bytes, this.bigints)
    try {
      const value = reader.read()
      return { value, used: reader.pos, incomplete: false }
    } catch (error) {
      if (error.incomplete) return { incomplete: true, value: undefined, used: 0 }
      throw error
    }
  }

  write(out, value) {
    if (value === null || value === undefined) {
      out.push(0xf6)
      return
    }
    if (typeof value === "boolean") {
      out.push(value ? 0xf5 : 0xf4)
      return
    }
    if (typeof value === "bigint") {
      this.writeBigInt(out, value)
      return
    }
    if (typeof value === "number") {
      // A number is sent as an int when it is one: integral, not negative
      // zero, and inside i64. Anything else is a float64.
      if (Object.is(value, -0) || !Number.isInteger(value) || value < -(2 ** 63) || value >= 2 ** 63) {
        this.writeFloat(out, value)
      } else if (Number.isSafeInteger(value)) {
        this.writeInt(out, value)
      } else {
        this.writeBigInt(out, BigInt(value))
      }
      return
    }
    if (typeof value === "string") {
      const bytes = new TextEncoder().encode(value)
      this.header(out, 3, bytes.length)
      for (const byte of bytes) out.push(byte)
      return
    }
    if (value instanceof Uint8Array) {
      this.header(out, 2, value.length)
      for (const byte of value) out.push(byte)
      return
    }
    if (Array.isArray(value)) {
      this.header(out, 4, value.length)
      for (const item of value) this.write(out, item)
      return
    }
    if (typeof value === "object") {
      const keys = Object.keys(value)
      this.header(out, 5, keys.length)
      for (const key of keys) {
        this.write(out, key)
        this.write(out, value[key])
      }
      return
    }
    throw new Error("unsupported value")
  }

  writeInt(out, value) {
    if (value >= 0) {
      this.header(out, 0, value)
      return
    }
    this.header(out, 1, -1 - value)
  }

  writeBigInt(out, value) {
    const min = -9223372036854775808n
    const max = 9223372036854775807n
    if (value < min || value > max) throw new Error("integer does not fit i64")
    if (value >= 0n) {
      this.header64(out, 0, value)
      return
    }
    this.header64(out, 1, -1n - value)
  }

  writeFloat(out, value) {
    const bytes = new Uint8Array(8)
    new DataView(bytes.buffer).setFloat64(0, value, false)
    out.push(0xfb, ...bytes)
  }

  header(out, major, argument) {
    const prefix = major << 5
    if (argument < 24) {
      out.push(prefix | argument)
    } else if (argument < 256) {
      out.push(prefix | 24)
      out.push(argument)
    } else if (argument < 65536) {
      out.push(prefix | 25)
      out.push((argument >> 8) & 0xff, argument & 0xff)
    } else if (argument < 2 ** 32) {
      out.push(prefix | 26)
      out.push((argument >>> 24) & 0xff, (argument >>> 16) & 0xff, (argument >>> 8) & 0xff, argument & 0xff)
    } else {
      this.header64(out, major, BigInt(argument))
    }
  }

  header64(out, major, argument) {
    out.push((major << 5) | 27)
    for (let shift = 56n; shift >= 0n; shift -= 8n) {
      out.push(Number((argument >> shift) & 0xffn))
    }
  }
}

// A response nests deeper than a request: every list and every variant adds a level.
const MAX_DEPTH = 256

class Reader {
  constructor(bytes, bigints) {
    this.bytes = bytes
    this.pos = 0
    this.depth = 0
    this.bigints = bigints
  }

  // An int in the range a number holds exactly is a number, unless the
  // caller asked for bigint everywhere.
  int(value) {
    if (this.bigints) return BigInt(value)
    if (typeof value !== "bigint") return value
    const max = BigInt(Number.MAX_SAFE_INTEGER)
    if (value > max || value < -max) return value
    return Number(value)
  }

  read() {
    this.depth += 1
    if (this.depth > MAX_DEPTH) throw new Error("CBOR nesting exceeds the limit")
    const initial = this.byte()
    const major = initial >> 5
    const info = initial & 0x1f
    if (info === 31) throw new Error("indefinite-length CBOR is not allowed")
    if (major === 7 && info === 27) {
      const bytes = this.take(8)
      const value = new DataView(bytes.buffer, bytes.byteOffset, 8).getFloat64(0, false)
      this.depth -= 1
      return value
    }
    const argument = this.argument(info)
    let value
    switch (major) {
      case 0:
        if (typeof argument === "bigint" && argument > 9223372036854775807n) {
          throw new Error("integer does not fit i64")
        }
        value = this.int(argument)
        break
      case 1:
        // The value is -1 - argument. The lowest i64 has argument 2^63 - 1.
        if (typeof argument === "bigint") {
          if (argument > 9223372036854775807n) throw new Error("negative integer does not fit i64")
          value = this.int(-1n - argument)
        } else {
          value = this.int(-1 - argument)
        }
        break
      case 2:
        value = new Uint8Array(this.take(argument))
        break
      case 3:
        value = new TextDecoder("utf-8", { fatal: true }).decode(this.take(argument))
        break
      case 4: {
        const items = []
        for (let i = 0; i < argument; i += 1) items.push(this.read())
        value = items
        break
      }
      case 5: {
        const map = {}
        for (let i = 0; i < argument; i += 1) {
          const key = this.read()
          if (typeof key !== "string") throw new Error("map keys must be text")
          if (Object.prototype.hasOwnProperty.call(map, key)) throw new Error(`duplicate map key ${key}`)
          Object.defineProperty(map, key, {
            value: this.read(),
            enumerable: true,
            writable: true,
            configurable: true,
          })
        }
        value = map
        break
      }
      case 6:
        throw new Error("CBOR tags are not allowed")
      case 7:
        if (argument === 20) value = false
        else if (argument === 21) value = true
        else if (argument === 22) value = null
        else throw new Error("unsupported CBOR simple value")
        break
      default:
        throw new Error("invalid CBOR")
    }
    this.depth -= 1
    return value
  }

  argument(info) {
    if (info < 24) return info
    if (info === 24) return this.byte()
    if (info === 25) return (this.byte() << 8) | this.byte()
    if (info === 26) return ((this.byte() << 24) | (this.byte() << 16) | (this.byte() << 8) | this.byte()) >>> 0
    if (info === 27) {
      let value = 0n
      for (let i = 0; i < 8; i += 1) value = (value << 8n) | BigInt(this.byte())
      return value
    }
    throw new Error("unsupported CBOR integer width")
  }

  take(len) {
    const length = typeof len === "bigint" ? Number(len) : len
    if (!Number.isSafeInteger(length) || length < 0 || length > this.bytes.length - this.pos) {
      const error = new Error("truncated CBOR")
      error.incomplete = true
      throw error
    }
    const slice = this.bytes.subarray(this.pos, this.pos + length)
    this.pos += length
    return slice
  }

  byte() {
    if (this.pos >= this.bytes.length) {
      const error = new Error("truncated CBOR")
      error.incomplete = true
      throw error
    }
    const byte = this.bytes[this.pos]
    this.pos += 1
    return byte
  }
}
