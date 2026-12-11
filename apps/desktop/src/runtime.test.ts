import assert from 'node:assert/strict'
import { test } from 'node:test'
import { availabilityFacts, availabilityProblem, connectionLabel, disconnected, readConnection } from './runtime.ts'

type Availability = Record<string, unknown> & { capabilities?: Record<string, unknown> | null }
const connected = (availability: Availability) => ({ phase: 'connected', instance: 'default', error: null, event: {
  event: 'snapshot', sequence: 1, resync: true, lifecycle: 'running', historyAvailable: false, availability,
} })
const unavailable = (): Availability => ({ daemonReachable: true, backendAvailable: false, backend: 'unavailable',
  audioRevision: null, appliedRevision: null, desiredRevision: null, nativeAudioProof: 'unverified',
  capabilities: { apply: false, mute: false, nativeActionDispatch: false } })
// Linux preview 0.1 shape from docs/linux-preview.md "Status truth" (now in tag
// archive/pre-pipeweaver-2026-12-11/main); legacy fields removed.
const live = (): Availability => ({ daemonReachable: true, backend: 'pipewire-session', backendAvailable: true,
  backendReason: null, desiredRevision: 7, appliedRevision: 7, audioApplied: true,
  endpointCounts: { ready: 3, needsConsent: 1, disarmed: 1 }, micCaptureActive: false,
  capabilities: { apply: true, mute: true, nativeActionDispatch: false } })
const idle = (): Availability => ({ ...live(), backendAvailable: false, backendReason: 'idle',
  desiredRevision: null, appliedRevision: null, audioApplied: false, endpointCounts: {} })
const snapshot = () => connected(unavailable())
// Exactly what the typed client in #137 serializes (Availability::idle and a live applied state).
const zeroCounts = { ready: 0, missing: 0, needsConsent: 0, disarmed: 0, bindingMismatch: 0, ambiguous: 0, unsupportedLayout: 0, error: 0 }
const typedIdle = (backend: 'unavailable' | 'pipewire-session'): Availability => ({
  daemonReachable: true, backendAvailable: false, backend,
  backendReason: backend === 'unavailable' ? 'not-available-in-preview' : 'idle',
  audioRevision: null, desiredRevision: null, appliedRevision: null, audioApplied: false, nativeAudioProof: 'unverified',
  capabilities: { apply: backend !== 'unavailable', mute: backend !== 'unavailable', nativeActionDispatch: false },
  endpointCounts: zeroCounts, micCaptureActive: false })

test('lifecycle connection is explicit, read-only and distinct from working audio', () => {
  assert.equal(connectionLabel(readConnection(disconnected())), 'Not connected')
  assert.equal(connectionLabel(readConnection(snapshot())), 'Connected · audio unavailable')
  assert.throws(() => readConnection({ ...disconnected(), phase: 'unknown' }))
  assert.throws(() => readConnection({ ...disconnected(), event: snapshot().event }))
  for (const field of ['backendAvailable', 'audioRevision', 'appliedRevision', 'desiredRevision']) {
    const state = snapshot()
    Object.assign(state.event.availability, { [field]: true })
    assert.throws(() => readConnection(state))
  }
  const state = snapshot()
  state.event.availability.capabilities!.apply = true
  assert.throws(() => readConnection(state))
  assert.throws(() => readConnection({ ...snapshot(), instance: null }))
  const stopped = readConnection({ ...snapshot(), phase: 'stopped', event: { event: 'lifecycle', sequence: 2, lifecycle: 'stopping', backendAvailable: false } })
  assert.equal(connectionLabel(stopped), 'Runtime stopping · not connected')
})

test('typed client status from #137 is accepted as emitted', () => {
  assert.equal(availabilityProblem(typedIdle('unavailable'), 'macos'), null)
  assert.equal(connectionLabel(readConnection(connected(typedIdle('unavailable')), 'linux')), 'Connected · audio unavailable')
  assert.equal(availabilityProblem(typedIdle('pipewire-session'), 'linux'), null)
  assert.equal(connectionLabel(readConnection(connected(typedIdle('pipewire-session')), 'linux')), 'Connected · audio unavailable (idle) · as of connect')
  const applied = { ...typedIdle('pipewire-session'), backendAvailable: true, backendReason: null, audioRevision: 12, appliedRevision: 12,
    desiredRevision: 12, audioApplied: true, micCaptureActive: true, endpointCounts: { ...zeroCounts, ready: 2, needsConsent: 1, unsupportedLayout: 1 } }
  assert.equal(availabilityProblem(applied, 'linux'), null)
  assert.equal(connectionLabel(readConnection(connected(applied))), 'Connected · audio applied · as of connect')
  assert.notEqual(availabilityProblem({ ...typedIdle('unavailable'), endpointCounts: { ...zeroCounts, needsConsent: 1 } }), null)
  assert.notEqual(availabilityProblem({ ...applied, endpointCounts: { 'needs-consent': 1 } }), null)
})

test('unavailable shape tolerates the preview additions and removed legacy fields', () => {
  const trimmed = unavailable() as Record<string, unknown>
  delete trimmed.audioRevision
  delete trimmed.nativeAudioProof
  delete trimmed.capabilities
  Object.assign(trimmed, { backendReason: 'not-available-in-preview', audioApplied: false, endpointCounts: {}, micCaptureActive: false })
  for (const platform of [undefined, 'windows', 'macos', 'linux'])
    assert.equal(availabilityProblem(trimmed, platform), null)
  // Retired fields sent as null grant nothing and are accepted.
  assert.equal(availabilityProblem({ ...unavailable(), capabilities: null, nativeAudioProof: null, endpointCounts: null }), null)
  assert.equal(connectionLabel(readConnection(connected(trimmed), 'macos')), 'Connected · audio unavailable')
  for (const change of [{ audioApplied: true }, { backendReason: 'idle' }, { endpointCounts: { ready: 1 } },
    { nativeAudioProof: 'verified' }, { backend: 'pipewire' }, { daemonReachable: false }, { micCaptureActive: true }, { foreignLinkRemovals: 1 }])
    assert.notEqual(availabilityProblem({ ...unavailable(), ...change }), null, JSON.stringify(change))
})

test('live pipewire-session shape is accepted on Linux', () => {
  for (const platform of [undefined, 'linux']) assert.equal(availabilityProblem(live(), platform), null)
  assert.equal(connectionLabel(readConnection(connected(live()), 'linux')), 'Connected · audio applied · as of connect')
  // Running with a newer accepted revision the worker has not acknowledged yet.
  const pending = { ...live(), desiredRevision: 8, audioApplied: false }
  assert.equal(connectionLabel(readConnection(connected(pending))), 'Connected · audio running, not yet applied · as of connect')
  // Endpoint errors may hold audioApplied false while revisions match (#136); claiming less is accepted.
  const problem = { ...live(), audioApplied: false, endpointCounts: { ready: 1, error: 1 } }
  assert.equal(availabilityProblem(problem), null)
  assert.equal(connectionLabel(readConnection(connected(problem))), 'Connected · audio running, endpoint problems · as of connect')
  // A running worker before the first apply has no revisions at all.
  assert.equal(availabilityProblem({ ...live(), desiredRevision: null, appliedRevision: null, audioApplied: false }), null)
  assert.equal(connectionLabel(readConnection(connected(idle()))), 'Connected · audio unavailable (idle) · as of connect')
  for (const reason of ['starting', 'stopped', 'restarting', 'failed', 'buggy-libpipewire', 'unsupported-rate', 'no-session'])
    assert.equal(availabilityProblem({ ...idle(), backendReason: reason, desiredRevision: 4 }), null, reason)
  // A worker that is starting may already have an accepted revision; capabilities may be off when idle.
  assert.equal(availabilityProblem({ ...idle(), capabilities: { apply: false, mute: false, nativeActionDispatch: false } }), null)
  // W3 may retire capabilities, audioRevision and nativeAudioProof.
  const retired = live()
  delete (retired as Record<string, unknown>).capabilities
  assert.equal(availabilityProblem({ ...retired, micCaptureActive: true, endpointCounts: { unsupportedLayout: 1 } }), null)
  assert.equal(availabilityProblem({ ...live(), capabilities: null, nativeAudioProof: null, endpointCounts: null }), null)
  // #136 counter for removed foreign links into Mixyard inputs.
  assert.equal(availabilityProblem({ ...live(), foreignLinkRemovals: 3 }), null)
  assert.equal(availabilityProblem({ ...unavailable(), foreignLinkRemovals: 0 }), null)
  // Legacy audioRevision, if kept, must mirror appliedRevision.
  assert.equal(availabilityProblem({ ...live(), audioRevision: 7, nativeAudioProof: 'unverified' }), null)
  assert.equal(availabilityProblem({ ...idle(), audioRevision: null }), null)
})

test('live shape rejects contradictions', () => {
  const cases: [string, Availability, string?][] = [
    ['applied without appliedRevision', { ...live(), appliedRevision: null }],
    ['applied while not running', { ...live(), backendAvailable: false, backendReason: 'restarting', appliedRevision: null }],
    ['applied with revision mismatch', { ...live(), appliedRevision: 6 }],
    ['applied without desiredRevision', { ...live(), desiredRevision: null }],
    ['appliedRevision while not running', { ...idle(), backendReason: 'stopped', appliedRevision: 3, desiredRevision: 3 }],
    ['available with a reason', { ...live(), backendReason: 'idle' }],
    ['unavailable without a reason', { ...idle(), backendReason: null }],
    ['unknown reason', { ...idle(), backendReason: 'sleeping' }],
    ['preview reason on Linux backend', { ...idle(), backendReason: 'not-available-in-preview' }],
    ['non-integer revision', { ...live(), appliedRevision: 7.5, desiredRevision: 7.5 }],
    ['negative revision', { ...live(), appliedRevision: -1, desiredRevision: -1 }],
    ['string revision', { ...live(), appliedRevision: '7', desiredRevision: '7' }],
    ['missing audioApplied', { ...live(), audioApplied: undefined }],
    ['audioRevision contradicts', { ...live(), audioRevision: 6 }],
    ['unknown nativeAudioProof', { ...live(), nativeAudioProof: 'verified' }],
    ['unknown endpoint state', { ...live(), endpointCounts: { connected: 1 } }],
    ['kebab-case count key', { ...live(), endpointCounts: { 'binding-mismatch': 1 } }],
    ['applied without accepted revision', { ...live(), desiredRevision: null, audioApplied: false }],
    ['negative foreignLinkRemovals', { ...live(), foreignLinkRemovals: -1 }],
    ['array capabilities', { ...live(), capabilities: [] as never }],
    ['negative endpoint count', { ...live(), endpointCounts: { ready: -1 } }],
    ['native action dispatch', { ...live(), capabilities: { apply: true, mute: true, nativeActionDispatch: true } }],
    ['malformed micCaptureActive', { ...live(), micCaptureActive: 'yes' }],
    ['non-boolean capability', { ...live(), capabilities: { apply: 'yes', mute: true, nativeActionDispatch: false } }],
    ['session backend on macOS', live(), 'macos'],
    ['session backend on Windows', idle(), 'windows'],
  ]
  for (const [name, availability, platform] of cases) {
    if (availability.audioApplied === undefined && 'audioApplied' in availability) delete availability.audioApplied
    assert.notEqual(availabilityProblem(availability, platform), null, name)
    assert.throws(() => readConnection(connected(availability), platform), /Audio controls remain locked/, name)
  }
})

test('diagnostic facts come from the snapshot', () => {
  assert.equal(availabilityFacts(unavailable() as never),
    'backend: unavailable · backendAvailable: false · audioRevision: null · appliedRevision: null · desiredRevision: null')
  assert.equal(availabilityFacts(live() as never),
    'backend: pipewire-session · backendAvailable: true · audioApplied: true · appliedRevision: 7 · desiredRevision: 7 · endpoints: ready 3, needsConsent 1, disarmed 1')
  assert.equal(availabilityFacts({ ...live(), micCaptureActive: true, endpointCounts: {} } as never),
    'backend: pipewire-session · backendAvailable: true · microphone capture active · audioApplied: true · appliedRevision: 7 · desiredRevision: 7')
  assert.equal(availabilityFacts({ ...idle(), foreignLinkRemovals: 2 } as never),
    'backend: pipewire-session · backendAvailable: false · backendReason: idle · audioApplied: false · appliedRevision: null · desiredRevision: null · foreign links removed: 2')
  assert.equal(availabilityFacts(idle() as never),
    'backend: pipewire-session · backendAvailable: false · backendReason: idle · audioApplied: false · appliedRevision: null · desiredRevision: null')
})

test('the shell platform reaches every connection check', async () => {
  const prior = Object.getOwnPropertyDescriptor(globalThis, 'window')
  const shell = (platform: string, runtime: unknown = disconnected()) =>
    ({ schemaVersion: 1, connected: (runtime as { phase: string }).phase === 'connected', runtime, trayCreated: false, platform, compact: false })
  const replies: Record<string, unknown> = { shell_status: shell('macos'), connect_runtime: connected(live()) }
  const calls: string[] = []
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { __TAURI_INTERNALS__: {
    invoke: async (command: string) => { calls.push(command); return replies[command] } } } })
  try {
    const bridge = await import('./bridge.ts')
    // Before any shellStatus, runtimeAction asks the shell for its platform first.
    await assert.rejects(bridge.runtimeAction('connect_runtime', 'default'), /Audio controls remain locked/)
    assert.deepEqual(calls, ['shell_status', 'connect_runtime'])
    replies.shell_status = shell('macos', connected(live()))
    await assert.rejects(bridge.shellStatus(), /Audio controls remain locked/)
    replies.shell_status = shell('macos')
    await bridge.shellStatus()
    await assert.rejects(bridge.runtimeAction('connect_runtime', 'default'), /Audio controls remain locked/)
    replies.shell_status = { ...(replies.shell_status as object), platform: 'linux' }
    await bridge.shellStatus()
    assert.equal((await bridge.runtimeAction('connect_runtime', 'default')).phase, 'connected')
  } finally {
    if (prior) Object.defineProperty(globalThis, 'window', prior); else Reflect.deleteProperty(globalThis, 'window')
  }
})
