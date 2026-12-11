import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { Api, StaleSessionError } from './api.ts'
import { ConsoleSession } from './session.ts'
import { copy, readConfig } from './model.ts'
import type { Snapshot } from './model.ts'
import { reactive, watch } from 'vue'

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>(done => { resolve = done })
  return { promise, resolve }
}
const config = () => readConfig(JSON.parse(readFileSync(new URL('./example-config.json', import.meta.url), 'utf8')))

test('local reconnect rejects delayed old CSRF response and immutable request serializes before I/O', async () => {
  const held = deferred<Response>(), arrived = deferred<void>()
  let token = 'old', submitted: unknown
  const api = new Api(async (path, init) => {
    if (path === '/api/session') return Response.json({ apiVersion: 1, csrfToken: token, audioAvailable: false })
    submitted = JSON.parse(String(init?.body)); arrived.resolve(); return held.promise
  })
  await api.connect()
  const body = { expectedRevision: 1, edit: { kind: 'rename', name: 'Original' } }
  const result = assert.rejects(api.post('/api/profiles/edit', body), StaleSessionError)
  await arrived.promise; body.edit.name = 'Later draft'; token = 'new'; await api.connect()
  held.resolve(Response.json({ storeRevision: 2 })); await result
  assert.deepEqual(submitted, { expectedRevision: 1, edit: { kind: 'rename', name: 'Original' } })
  assert.equal(api.token, 'new')
})

test('an obsolete operation cannot release a new session busy guard', async () => {
  const old = deferred<Response>(), fresh = deferred<Response>()
  let n = 0
  const api = new Api(async path => path === '/api/session' ? Response.json({ apiVersion: 1, csrfToken: 'local', audioAvailable: false }) : ++n === 1 ? old.promise : fresh.promise)
  await api.connect()
  const session = new ConsoleSession(api)
  session.local = config()
  const first = session.validate()
  session.invalidate()
  const second = session.validate()
  old.resolve(Response.json({ valid: true })); await first
  assert.equal(session.busy, true)
  assert.equal(session.validated, false)
  fresh.resolve(Response.json({ valid: true })); await second
  assert.equal(session.busy, false)
  assert.equal(session.validated, true)
})

test('consumer continuations cannot restore validation, inspection or a snapshot after concurrent authority loss', async () => {
  const snapshot: Snapshot = { format: 'mixyard-local-drafts', schemaVersion: 1, storeRevision: 0, configRevision: 1, profiles: [], draft: config(), previousDraft: null }
  const inventory = JSON.parse(readFileSync(new URL('./example-inventory.json', import.meta.url), 'utf8'))
  const api = reactive(new Api(async path => {
    if (path === '/api/session') return Response.json({ apiVersion: 1, csrfToken: 'local', audioAvailable: false })
    if (path === '/api/profiles/read' || path === '/api/profiles/edit') return Response.json(snapshot)
    if (path === '/api/status') return Response.json({ connected: false, snapshot: null, error: null })
    if (path === '/api/validate') return Response.json({ valid: true })
    if (path === '/api/inspect') return Response.json({ schemaVersion: 1, mode: 'routing-inspection', configRevision: config().revision, inventoryRevision: inventory.revision, inventoryEvidence: inventory.evidence, nativeState: 'unknown', liveLevels: null, planAvailable: false, preflightError: 'Fixture boundary', plan: null, findings: [], sources: [], mixes: [], sends: [], outputs: [], capacity: [] })
    throw Error(`Unexpected fixture route ${String(path)}`)
  }))
  const session = reactive(new ConsoleSession(api))
  const stop = watch(() => api.epoch, () => session.invalidate(), { flush: 'sync' })
  const post = api.post.bind(api)
  let revokeAfter = ''
  api.post = (path, body) => {
    const result = post(path, body)
    // Observe a real Api completion before its awaiting consumer resumes. This
    // models a concurrent revocation in the promise-continuation gap.
    void result.then(() => { if (path === revokeAfter) api.disconnect('Controller revoked') }, () => {})
    return result
  }
  try {
    for (const path of ['/api/validate', '/api/inspect', '/api/profiles/edit']) {
      revokeAfter = ''; await session.refresh(); session.inventory = inventory
      revokeAfter = path
      if (path === '/api/validate') await session.validate()
      else if (path === '/api/inspect') await session.inspect()
      else await session.edit({ kind: 'draft', config: config() })
      assert.equal(api.connected, false)
      assert.equal(session.validated, false)
      assert.equal(session.inspection, null)
      assert.equal(session.snapshot, null)
      assert.equal(session.notice, '')
    }
  } finally { stop() }
})

test('a rejected old save cannot pause writes after a fresh successful reconnect', async () => {
  let store: Snapshot = { format: 'mixyard-local-drafts', schemaVersion: 1, storeRevision: 0, configRevision: 1, profiles: [], draft: config(), previousDraft: null }
  let token = 0, hold: { arrived: ReturnType<typeof deferred<void>>; release: ReturnType<typeof deferred<void>> } | null = null
  const reply = (status: number, body: unknown) => Response.json(body, { status })
  const api = new Api(async (path, init) => {
    if (path === '/api/session') return reply(200, { apiVersion: 1, csrfToken: `token-${++token}`, audioAvailable: false })
    const sent = (init?.headers as Record<string, string>)['X-Mixyard-Token']
    const body = JSON.parse(String(init?.body))
    if (path === '/api/profiles/edit' && hold) {
      const pending = hold; hold = null; pending.arrived.resolve(); await pending.release.promise
    }
    // The service rejects a superseded session token.
    if (sent !== `token-${token}`) return reply(403, { error: { code: 'invalid-token', message: 'Stale session token' } })
    if (path === '/api/profiles/read') return reply(200, copy(store))
    if (path === '/api/status') return reply(200, { connected: false, snapshot: null, error: null })
    if (path === '/api/profiles/edit') {
      if (body.expectedRevision !== store.storeRevision) return reply(409, { error: { code: 'store-conflict', message: 'Fresh read required' } })
      store = { ...store, storeRevision: store.storeRevision + 1, configRevision: store.configRevision + 1, draft: copy(body.edit.config) }
      store.draft!.revision = store.configRevision
      return reply(200, copy(store))
    }
    return reply(404, { error: { code: 'not-found', message: 'Not a fixture route' } })
  })
  const session = new ConsoleSession(api)
  await session.refresh()
  hold = { arrived: deferred<void>(), release: deferred<void>() }
  const held = hold, old = session.edit({ kind: 'draft', config: copy(session.local!) })
  await held.arrived.promise
  session.api.disconnect(); session.invalidate(); await session.refresh()
  assert.equal(session.needsRefresh, false)
  assert.equal(session.canWrite, true)
  const fresh = session.snapshot
  held.release.resolve(); await old
  assert.equal(session.snapshot, fresh)
  assert.equal(session.needsRefresh, false)
  assert.equal(session.canWrite, true)
  assert.equal(session.error, '')
})

test('a host-held Api lifecycle change notifies consumers through the original reference', async () => {
  const host = new Api(async () => Response.json({ apiVersion: 1, csrfToken: 'local', audioAvailable: false }))
  const observed = reactive(host), epochs: number[] = []
  const stop = watch(() => observed.epoch, value => epochs.push(value), { flush: 'sync' })
  try {
    await observed.connect()
    const before = epochs.length
    host.disconnect('Host revoked this session')
    assert.equal(epochs.length, before + 1)
    assert.equal(observed.connected, false)
    assert.equal(observed.connectionError, 'Host revoked this session')
  } finally { stop() }
})
