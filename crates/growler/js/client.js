// Browser and Node. Uses global fetch. No Node builtins.

export class GrowlerError extends Error {
  constructor(error) {
    super(error?.message || "growler error")
    this.code = error?.code || "internal"
    this.details = error?.details
  }
}

export class Wire {
  constructor(options) {
    if (!options || typeof options.url !== "string" || options.url.length === 0) {
      throw new Error("Wire requires a url")
    }
    this.url = options.url
    this.headers = options.headers || {}
    this.credentials = options.credentials
    this.cbor = new Cbor()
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

  object(path, args, options) {
    return new ObjectCall(this, path, args || {}, options || null)
  }

  async scalar(path, args, options) {
    return this.call(path, args || {}, null, options || null)
  }

  openCall(path, args, options) {
    return new Call(
      this,
      Array.isArray(path) ? path : [path],
      args || {},
      options || null,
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
        mutate: Boolean(options?.mutate),
        idempotency: options?.idempotency || null,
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
    let prepared
    try {
      prepared = batch.map((job) => this.prepare(job))
    } catch (error) {
      for (const job of batch) job.reject(error)
      return
    }
    const reads = prepared.filter((job) => !job.mutate)
    const writes = prepared.filter((job) => job.mutate)
    if (reads.length) await this.dispatch(reads)
    for (const job of writes) await this.dispatch([job])
  }

  prepare(job) {
    return job
  }

  async dispatch(accepted) {
    if (accepted.length === 0) return
    const keys = [...new Set(accepted.map((job) => job.idempotency).filter(Boolean))]
    if (keys.length > 1) {
      const error = new GrowlerError({ code: "bad_request", message: "one idempotency key per POST" })
      for (const job of accepted) job.reject(error)
      return
    }
    const mutate = accepted.some((job) => job.mutate)
    const key = keys[0] || (mutate ? randomId() : null)
    try {
      const root = {}
      for (const job of accepted) {
        const stepped = job.steps?.length
        const leaf = stepped
          ? { $args: job.args }
          : job.select && job.select !== true
            ? { $args: job.args, ...job.select }
            : { $args: job.args }
        if (job.at != null) leaf.$at = job.at
        if (job.slice) leaf.$slice = job.slice
        job.methodRead = placeAliased(root, job.names, leaf)
        let cursor = root
        for (const key of job.methodRead) cursor = cursor[key]
        job.stepReads = stepped ? installSteps(cursor, job.steps, job.select) : null
      }
      const decoded = await this.post(root, key)
      if (decoded.status === "error") {
        const error = new GrowlerError(decoded.error || { code: "internal", message: "call failed" })
        for (const job of accepted) job.reject(error)
        return
      }
      for (const job of accepted) {
        try {
          const methodNode = readPath(decoded.data?.$root, job.methodRead)
          job.resolve(readSteps(methodNode, job.stepReads || [], job.leaf))
        } catch (error) {
          job.reject(error)
        }
      }
    } catch (error) {
      for (const job of accepted) job.reject(error)
    }
  }

  open(path, args, select) {
    const names = Array.isArray(path) ? path : [path]
    const controller = new AbortController()
    const wire = this
    const snapshots = (async function* () {
      const root = {}
      const leaf = select ? { $args: args || {}, ...select } : { $args: args || {} }
      place(root, names, leaf)
      const extra = typeof wire.headers === "function" ? await wire.headers() : wire.headers
      const response = await fetch(wire.url, {
        method: "POST",
        cache: "no-store",
        credentials: wire.credentials,
        signal: controller.signal,
        headers: { "content-type": "application/cbor", ...extra },
        body: wire.cbor.encode({ v: 1, id: randomId(), live: true, $root: root }),
      })
      if (!response.ok || !response.body) {
        throw await errorFrom(wire, response)
      }
      rejectOversized(response, wire.maxBytes)
      const reader = response.body.getReader()
      let buffer = new Uint8Array(0)
      while (true) {
        const chunk = await reader.read()
        if (chunk.value) buffer = concatBytes(buffer, chunk.value)
        if (buffer.length > wire.maxBytes) {
          throw new GrowlerError({ code: "too_large", message: "response is too large" })
        }
        while (buffer.length > 0) {
          const decoded = wire.cbor.decodeOne(buffer)
          if (decoded.incomplete) break
          buffer = buffer.subarray(decoded.used)
          if (decoded.value?.kind === "ping") continue
          if (!decoded.value || typeof decoded.value !== "object" || decoded.value.v == null) {
            throw new GrowlerError({ code: "bad_request", message: "live item is not an envelope" })
          }
          yield decoded.value
          if (decoded.value?.status === "error") return
        }
        if (chunk.done) {
          if (buffer.length > 0) {
            throw new GrowlerError({ code: "bad_request", message: "truncated live item" })
          }
          break
        }
      }
    })()
    return { snapshots, close() { controller.abort() } }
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
    const timer = this.timeoutMs > 0 ? setTimeout(() => controller.abort(), this.timeoutMs) : null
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
    } finally {
      if (timer) clearTimeout(timer)
      if (upstream) upstream.removeEventListener("abort", onAbort)
    }
  }
}

async function errorFrom(wire, response) {
  let decoded = null
  try {
    decoded = wire.cbor.decode(await readCapped(response, wire.maxBytes))
  } catch {
    decoded = null
  }
  const error = decoded?.error
  if (error && typeof error === "object") {
    return new GrowlerError({
      code: error.code || httpCode(response.status),
      message: error.message || `HTTP ${response.status}`,
      details: error.details,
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

function placeAliased(root, names, leaf) {
  let cursor = root
  const read = []
  for (let i = 0; i < names.length - 1; i += 1) {
    const name = names[i]
    if (!cursor[name] || cursor[name] === true || cursor[name].$field) cursor[name] = {}
    cursor = cursor[name]
    read.push(name)
  }
  const name = names[names.length - 1]
  const existing = cursor[name]
  if (!existing) {
    cursor[name] = leaf
    read.push(name)
    return read
  }
  if (sameCall(existing, leaf)) {
    cursor[name] = mergeSelection(existing, leaf)
    read.push(name)
    return read
  }
  const alias = nextAlias(cursor)
  cursor[alias] = { $field: name, ...leaf }
  read.push(alias)
  return read
}

function sameCall(existing, leaf) {
  return sameValue(existing.$args || {}, leaf.$args || {})
    && (existing.$at ?? null) === (leaf.$at ?? null)
    && sameValue(existing.$slice || null, leaf.$slice || null)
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
    return leftKeys.every((key) => sameValue(left[key], right[key]))
  }
  return Object.is(left, right)
}

function mergeSelection(existing, next) {
  const out = { ...existing }
  for (const key of Object.keys(next)) {
    if (key === "$on" && out.$on && next.$on && typeof out.$on === "object" && typeof next.$on === "object") {
      out.$on = mergeSelection(out.$on, next.$on)
      continue
    }
    if (key.startsWith("$")) {
      if (out[key] === undefined) out[key] = next[key]
      continue
    }
    if (out[key] !== undefined && distinctCall(out[key], next[key])) {
      const alias = nextAlias(out)
      out[alias] = next[key] === true ? { $field: key } : { $field: key, ...next[key] }
      continue
    }
    out[key] = mergeValue(out[key], next[key])
  }
  return out
}

function mergeValue(existing, next) {
  if (existing === true && next === true) return true
  if (existing === true) return hasCall(next) ? next : true
  if (next === true) return hasCall(existing) ? existing : true
  if (!existing || typeof existing !== "object" || !next || typeof next !== "object") return next
  return mergeSelection(existing, next)
}

function hasCall(node) {
  if (!node || typeof node !== "object") return false
  if (node.$args || node.$at != null || node.$slice) return true
  return Object.keys(node).some((key) => !key.startsWith("$") && hasCall(node[key]))
}

function distinctCall(existing, incoming) {
  if (!existing || typeof existing !== "object" || !incoming || typeof incoming !== "object") return false
  const marked = (node) => node.$args || node.$at != null || node.$slice
  if (!marked(existing) && !marked(incoming)) return false
  return !sameCall(existing, incoming)
}

function installSteps(cursor, steps, tail) {
  const reads = []
  let parent = cursor
  for (let i = 0; i < steps.length; i += 1) {
    const step = steps[i]
    const last = i === steps.length - 1
    const piece = stepPiece(step, last ? tail : null)
    const key = placeField(parent, step.name, piece)
    reads.push({ ...step, key })
    if (!last) parent = descend(parent, key, step)
  }
  return reads
}

function stepPiece(step, tail) {
  const node = {}
  if (step.args) node.$args = step.args
  if (step.at != null) node.$at = step.at
  if (step.slice) node.$slice = step.slice
  if (step.variant) {
    node.$on = { [step.variant]: tail == null || tail === true ? true : tail }
    return node
  }
  if (tail == null) return Object.keys(node).length ? node : {}
  if (tail === true) return Object.keys(node).length ? node : true
  return { ...node, ...tail }
}

function placeField(parent, name, incoming) {
  const existing = parent[name]
  if (existing === undefined) {
    parent[name] = incoming
    return name
  }
  if (distinctCall(existing, incoming)) {
    const alias = nextAlias(parent)
    parent[alias] = incoming === true ? { $field: name } : { $field: name, ...incoming }
    return alias
  }
  parent[name] = mergeValue(existing, incoming)
  return name
}

function descend(parent, key, step) {
  const placed = parent[key]
  if (step.variant) {
    if (!placed.$on[step.variant] || placed.$on[step.variant] === true) placed.$on[step.variant] = {}
    return placed.$on[step.variant]
  }
  if (placed === true) {
    parent[key] = {}
    return parent[key]
  }
  return placed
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

function narrowInt(value) {
  if (typeof value !== "bigint") return value
  const max = BigInt(Number.MAX_SAFE_INTEGER)
  if (value > max || value < -max) return value
  return Number(value)
}

function readPath(root, names) {
  let slot = root
  for (const name of names) slot = slot?.[name]
  return slot
}

export class Call {
  constructor(wire, names, args, options, steps, index, window) {
    this.wire = wire
    this.names = names
    this.args = args
    this.options = options
    this.steps = steps
    this.index = index
    this.window = window
  }

  field(name) {
    return new Call(this.wire, this.names, this.args, this.options, this.steps.concat([{ name }]), this.index, this.window)
  }

  variant(name) {
    const steps = this.steps.slice()
    if (steps.length === 0) return this
    const last = { ...steps[steps.length - 1], variant: name }
    steps[steps.length - 1] = last
    return new Call(this.wire, this.names, this.args, this.options, steps, this.index, this.window)
  }

  at(index) {
    if (this.steps.length === 0) {
      return new Call(this.wire, this.names, this.args, this.options, this.steps, index, null)
    }
    const steps = this.steps.slice()
    steps[steps.length - 1] = { ...steps[steps.length - 1], at: index }
    return new Call(this.wire, this.names, this.args, this.options, steps, this.index, this.window)
  }

  slice(start, end) {
    const window = [start, end]
    if (this.steps.length === 0) {
      return new Call(this.wire, this.names, this.args, this.options, this.steps, null, window)
    }
    const steps = this.steps.slice()
    steps[steps.length - 1] = { ...steps[steps.length - 1], slice: window }
    return new Call(this.wire, this.names, this.args, this.options, steps, this.index, this.window)
  }

  method(name, args, options) {
    const opts = options?.mutate ? Object.assign({}, this.options, { mutate: true }) : this.options
    return new Call(this.wire, this.names, this.args, opts, this.steps.concat([{ name, args: args || {} }]), this.index, this.window)
  }

  value() {
    return this.fetch(true, true)
  }

  fetch(select, leaf) {
    const options = Object.assign({}, this.options)
    if (leaf) options.leaf = true
    if (options.mutate && !options.idempotency) {
      options.idempotency = randomId()
      this.options = Object.assign({}, this.options, { idempotency: options.idempotency })
    }
    return this.wire.call(
      this.names,
      this.args,
      select,
      options,
      this.steps,
      this.index,
      this.window,
    )
  }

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
  let slot = root
  for (const step of steps) {
    if (slot == null) {
      if (leaf) throw new GrowlerError({ code: "not_found", message: "null" })
      return null
    }
    if (slot.$error) {
      if (leaf) throw new GrowlerError(slot.$error)
      return slot
    }
    const key = step.key || step.name
    if (step.variant) {
      slot = slot[key]
      if (slot == null) {
        if (leaf) throw new GrowlerError({ code: "not_found", message: "null" })
        return null
      }
      if (slot.$error) {
        if (leaf) throw new GrowlerError(slot.$error)
        return slot
      }
      if (!Object.prototype.hasOwnProperty.call(slot, step.variant)) {
        if (leaf) throw new GrowlerError({ code: "conflict", message: step.variant })
        return slot
      }
      slot = slot[step.variant]
      continue
    }
    slot = slot[key]
  }
  if (leaf && (slot == null)) throw new GrowlerError({ code: "not_found", message: "null" })
  if (leaf && slot.$error) throw new GrowlerError(slot.$error)
  return slot
}

export class ObjectCall {
  constructor(wire, name, args, options) {
    this.wire = wire
    this.name = name
    this.args = args
    this.options = options
  }

  $fetch(select) {
    return this.wire.call(this.name, this.args, select || {}, this.options)
  }

  $leaf(name) {
    return this.$fetch({ [name]: true }).then((value) => {
      if (value == null) throw new GrowlerError({ code: "not_found", message: "null" })
      if (value.$error) throw new GrowlerError(value.$error)
      if (value[name] == null) throw new GrowlerError({ code: "not_found", message: "null" })
      if (value[name].$error) throw new GrowlerError(value[name].$error)
      return value[name]
    })
  }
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

export class Cbor {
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
    const reader = new Reader(bytes)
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
      if (!Number.isInteger(value)) {
        this.writeFloat(out, value)
        return
      }
      this.writeInt(out, value)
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
    if (!Number.isSafeInteger(value)) {
      this.writeBigInt(out, BigInt(value))
      return
    }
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

class Reader {
  constructor(bytes) {
    this.bytes = bytes
    this.pos = 0
    this.depth = 0
  }

  read() {
    this.depth += 1
    if (this.depth > 32) throw new Error("CBOR nesting exceeds the limit")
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
        value = narrowInt(argument)
        break
      case 1: {
        const minArg = 9223372036854775808n
        if (typeof argument === "bigint") {
          if (argument > minArg) throw new Error("negative integer does not fit i64")
          value = argument === minArg ? -9223372036854775808n : narrowInt(-1n - argument)
        } else {
          value = -1 - argument
        }
        break
      }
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
