// Lifecycle data is read-only here: this panel never applies, mutes or arms audio.
// It accepts the two status shapes in docs/linux-preview.md ("Status truth"; now in tag
// archive/pre-pipeweaver-2026-12-11/main) and rejects anything that claims more than the
// runtime can have proven.
export type BackendReason = 'idle' | 'starting' | 'stopped' | 'restarting' | 'failed'
  | 'buggy-libpipewire' | 'unsupported-rate' | 'no-session' | 'not-available-in-preview'
export type EndpointState = 'ready' | 'missing' | 'needs-consent' | 'disarmed' | 'binding-mismatch'
  | 'ambiguous' | 'unsupported-layout' | 'error'
// Counts use the typed client's camelCase keys (needsConsent, bindingMismatch, unsupportedLayout).
export type EndpointCountKey = 'ready' | 'missing' | 'needsConsent' | 'disarmed' | 'bindingMismatch'
  | 'ambiguous' | 'unsupportedLayout' | 'error'
export type EndpointCounts = Partial<Record<EndpointCountKey, number>>

// Windows, macOS and pre-preview runtimes: no backend, no audio controls.
export type UnavailableAvailability = {
  daemonReachable: true; backendAvailable: false; backend: 'unavailable'
  backendReason?: 'not-available-in-preview'; audioApplied?: false; endpointCounts?: EndpointCounts | null
  micCaptureActive?: false; foreignLinkRemovals?: 0
  audioRevision?: null; appliedRevision: null; desiredRevision: null
  nativeAudioProof?: 'unverified' | null
  capabilities?: { apply: false; mute: false; nativeActionDispatch: false } | null
}
// Linux preview 0.1: the engine attached to the user's PipeWire session.
export type SessionAvailability = {
  daemonReachable: true; backend: 'pipewire-session'; backendAvailable: boolean
  backendReason?: BackendReason | null; audioApplied: boolean; endpointCounts?: EndpointCounts | null
  micCaptureActive?: boolean; foreignLinkRemovals?: number
  audioRevision?: number | null; appliedRevision: number | null; desiredRevision: number | null
  // Legacy fields W3 may retire (absent or null); when present they must not contradict the status.
  nativeAudioProof?: 'unverified' | null
  capabilities?: { apply: boolean; mute: boolean; nativeActionDispatch: false } | null
}
export type Availability = UnavailableAvailability | SessionAvailability
export type RuntimeEvent =
  | { event: 'snapshot'; sequence: 1; resync: true; lifecycle: 'running'; availability: Availability; historyAvailable: false }
  | { event: 'lifecycle'; sequence: 2; lifecycle: 'stopping'; backendAvailable: false }
export type ConnectionStatus = {
  phase: 'disconnected' | 'connecting' | 'connected' | 'stopped'
  instance: string | null; event: RuntimeEvent | null; error: string | null
}
export const disconnected = (): ConnectionStatus => ({ phase: 'disconnected', instance: null, event: null, error: null })

const reasons: readonly string[] = ['idle', 'starting', 'stopped', 'restarting', 'failed', 'buggy-libpipewire',
  'unsupported-rate', 'no-session', 'not-available-in-preview']
const countKeys: readonly string[] = ['ready', 'missing', 'needsConsent', 'disarmed', 'bindingMismatch',
  'ambiguous', 'unsupportedLayout', 'error']
const isRevision = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0
const revisionOrNull = (v: unknown) => v === null || isRevision(v)
const absentOr = (a: Record<string, unknown>, key: string, ok: (v: unknown) => boolean) => !(key in a) || ok(a[key])
// Retired fields may disappear or be sent as null; either grants nothing.
const retiredOr = (a: Record<string, unknown>, key: string, ok: (v: unknown) => boolean) => a[key] == null || ok(a[key])

function validCounts(v: unknown, allZero: boolean): boolean {
  if (v === null || typeof v !== 'object' || Array.isArray(v)) return false
  return Object.entries(v).every(([k, n]) => countKeys.includes(k) && isRevision(n) && (!allZero || n === 0))
}

// Returns a reason the availability is rejected, or null when it is consistent.
export function availabilityProblem(value: unknown, platform?: string): string | null {
  if (value === null || typeof value !== 'object') return 'missing availability'
  const a = value as Record<string, unknown>
  if (a.daemonReachable !== true) return 'daemon not reachable'
  // Capabilities may be retired; a missing or null block grants nothing.
  const caps = (a.capabilities ?? { apply: false, mute: false, nativeActionDispatch: false }) as Record<string, unknown>
  if (typeof caps !== 'object' || Array.isArray(caps) || caps.nativeActionDispatch !== false) return 'unsupported capabilities'
  if (!retiredOr(a, 'nativeAudioProof', v => v === 'unverified')) return 'unsupported nativeAudioProof'
  if (a.backend === 'unavailable') {
    if (a.backendAvailable !== false) return 'backend unavailable but reported available'
    if (caps.apply !== false || caps.mute !== false) return 'unavailable backend claims audio capabilities'
    if (a.appliedRevision !== null || a.desiredRevision !== null || !absentOr(a, 'audioRevision', v => v === null))
      return 'unavailable backend reports revisions'
    if (!absentOr(a, 'audioApplied', v => v === false)) return 'unavailable backend claims applied audio'
    if (!absentOr(a, 'backendReason', v => v === 'not-available-in-preview')) return 'unsupported backendReason'
    if (!retiredOr(a, 'endpointCounts', v => validCounts(v, true))) return 'unavailable backend reports endpoints'
    if (!absentOr(a, 'micCaptureActive', v => v === false)) return 'unavailable backend reports mic capture'
    if (!absentOr(a, 'foreignLinkRemovals', v => v === 0)) return 'unavailable backend reports link removals'
    return null
  }
  if (a.backend !== 'pipewire-session') return 'unsupported backend'
  if (platform !== undefined && platform !== 'linux') return `pipewire-session backend on ${platform}`
  if (typeof a.backendAvailable !== 'boolean' || typeof a.audioApplied !== 'boolean') return 'malformed availability'
  if (typeof caps.apply !== 'boolean' || typeof caps.mute !== 'boolean') return 'malformed capabilities'
  if (!revisionOrNull(a.appliedRevision) || !revisionOrNull(a.desiredRevision)) return 'malformed revisions'
  if (!retiredOr(a, 'endpointCounts', v => validCounts(v, false))) return 'malformed endpointCounts'
  if (!absentOr(a, 'micCaptureActive', v => typeof v === 'boolean')) return 'malformed micCaptureActive'
  if (!absentOr(a, 'foreignLinkRemovals', isRevision)) return 'malformed foreignLinkRemovals'
  // Legacy field: absent, null, or (if W3 keeps it) the applied revision.
  if (!absentOr(a, 'audioRevision', v => v === null || v === a.appliedRevision)) return 'audioRevision contradicts appliedRevision'
  if (a.backendAvailable) {
    if (a.backendReason !== undefined && a.backendReason !== null) return 'available backend carries a reason'
  } else {
    if (typeof a.backendReason !== 'string' || !reasons.includes(a.backendReason) || a.backendReason === 'not-available-in-preview')
      return 'unavailable session backend needs a reason'
    if (a.appliedRevision !== null) return 'appliedRevision set while not running'
  }
  if (a.appliedRevision !== null && a.desiredRevision === null) return 'appliedRevision without an accepted desiredRevision'
  // One-way on purpose: claiming less is safe, and the contract lets endpoint
  // errors hold audioApplied false while the revisions match (#136).
  if (a.audioApplied && !(a.backendAvailable && a.appliedRevision !== null && a.appliedRevision === a.desiredRevision))
    return 'audioApplied without matching applied and desired revisions'
  return null
}

export function readConnection(value: unknown, platform?: string): ConnectionStatus {
  const status = value as ConnectionStatus | null
  if (!status || !['disconnected', 'connecting', 'connected', 'stopped'].includes(status.phase)
    || !(status.instance === null || typeof status.instance === 'string')
    || !(status.error === null || typeof status.error === 'string')) throw new Error('Unsupported runtime connection state.')
  if (status.phase === 'connected') {
    const event = status.event
    if (!event || event.event !== 'snapshot' || event.sequence !== 1 || event.resync !== true
      || event.lifecycle !== 'running' || event.historyAvailable !== false
      || availabilityProblem(event.availability, platform) !== null)
      throw new Error('Runtime capability mismatch. Audio controls remain locked.')
  } else if (status.phase === 'stopped') {
    const e = status.event
    if (!e || e.event !== 'lifecycle' || e.sequence !== 2 || e.lifecycle !== 'stopping' || e.backendAvailable !== false)
      throw new Error('Unsupported runtime lifecycle event.')
  } else if (status.event !== null) throw new Error('Disconnected runtime state contains live data.')
  if ((status.phase === 'connected' || status.phase === 'connecting' || status.phase === 'stopped') && !status.instance)
    throw new Error('Runtime instance is missing.')
  return status
}

export function connectionLabel(status: ConnectionStatus): string {
  if (status.phase === 'connected') {
    const a = status.event?.event === 'snapshot' ? status.event.availability : null
    if (!a || a.backend === 'unavailable') return 'Connected · audio unavailable'
    // The shell keeps the snapshot taken at connect; a session backend can change after it.
    // Matching revisions without audioApplied means an endpoint problem, not a pending apply (#136).
    const state = !a.backendAvailable ? `audio unavailable (${a.backendReason})`
      : a.audioApplied ? 'audio applied'
      : a.appliedRevision !== null && a.appliedRevision === a.desiredRevision ? 'audio running, endpoint problems'
      : 'audio running, not yet applied'
    return `Connected · ${state} · as of connect`
  }
  return status.phase === 'connecting' ? 'Connecting…'
    : status.phase === 'stopped' ? 'Runtime stopping · not connected' : 'Not connected'
}

// Plain-text facts for the diagnostics panel, always taken from the connect-time snapshot itself.
export function availabilityFacts(a: Availability): string {
  const facts = [`backend: ${a.backend}`, `backendAvailable: ${a.backendAvailable}`]
  if (a.backendReason) facts.push(`backendReason: ${a.backendReason}`)
  if (a.micCaptureActive) facts.push('microphone capture active')
  if ('audioApplied' in a && a.audioApplied !== undefined) facts.push(`audioApplied: ${a.audioApplied}`)
  if ('audioRevision' in a) facts.push(`audioRevision: ${a.audioRevision}`)
  facts.push(`appliedRevision: ${a.appliedRevision}`, `desiredRevision: ${a.desiredRevision}`)
  if (a.endpointCounts) {
    const counts = Object.entries(a.endpointCounts).filter(([, n]) => n).map(([k, n]) => `${k} ${n}`)
    if (counts.length) facts.push(`endpoints: ${counts.join(', ')}`)
  }
  if ('foreignLinkRemovals' in a && a.foreignLinkRemovals) facts.push(`foreign links removed: ${a.foreignLinkRemovals}`)
  return facts.join(' · ')
}
