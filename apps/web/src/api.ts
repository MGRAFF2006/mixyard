import { dspJson } from './dsp-json.ts'
import { object, string } from './model.ts'
import { shallowReactive } from 'vue'

export type SessionState = { connected: boolean; epoch: number }
export class StaleSessionError extends Error {
  constructor() { super('Service session changed. Old completion discarded; refresh and review before another action.') }
}

export class ApiError extends Error {
  status: number
  code: string
  constructor(status: number, code: string, message: string) { super(message); this.status = status; this.code = code }
}
export class Api {
  // Lifecycle changes also originate from a host retaining the original Api,
  // outside App's proxy. Keep the state itself observable for every caller.
  private readonly state = shallowReactive<{ token: string | null; epoch: number; connectionError: string }>({ token: null, epoch: 0, connectionError: '' })
  get token() { return this.state.token }
  set token(value: string | null) { this.state.token = value }
  get epoch() { return this.state.epoch }
  set epoch(value: number) { this.state.epoch = value }
  get connectionError() { return this.state.connectionError }
  set connectionError(value: string) { this.state.connectionError = value }
  private fetcher: typeof fetch
  private requests = new Set<AbortController>()
  // Relative paths only; the host-supplied fetcher owns the transport to the
  // local service. Authority is the service's per-session CSRF token.
  constructor(fetcher: typeof fetch = (input, init) => fetch(input, init)) { this.fetcher = fetcher }
  get connected() { return this.token !== null }
  assertEpoch(epoch: number) { if (epoch !== this.epoch) throw new StaleSessionError() }
  disconnect(reason = '') {
    this.connectionError = reason; this.token = null; this.epoch++
    for (const controller of this.requests) controller.abort()
    this.requests.clear()
  }
  async connect() {
    this.disconnect()
    const epoch = this.epoch
    const v = object(await this.request('/api/session'))
    this.assertEpoch(epoch)
    if (v.apiVersion !== 1 || v.audioAvailable !== false) throw new Error('Unsupported API session. Reload after updating the service.')
    this.token = string(v.csrfToken)
  }
  async post(path: string, body: unknown = {}): Promise<unknown> {
    if (!/^\/api\/[a-z0-9/-]+$/.test(path)) throw Error('Unsupported API route.')
    if (!this.token) throw new Error('Service session unavailable. Refresh to reconnect.')
    return this.request(path, body)
  }
  private apiError(status: number, value: unknown) {
    const e = object(object(value).error)
    return new ApiError(status, string(e.code), string(e.message))
  }
  private async request(path: string, body?: unknown): Promise<unknown> {
    const epoch = this.epoch, token = this.token
    // Serialization precedes I/O: later edits cannot retarget or change a write.
    const serialized = body === undefined ? undefined : path.startsWith('/api/dsp/') ? dspJson(body) : JSON.stringify(body)
    const controller = new AbortController(), timeout = setTimeout(() => controller.abort(), 12_000)
    this.requests.add(controller)
    try {
      const response = await this.fetcher(path, {
        method: body === undefined ? 'GET' : 'POST', credentials: 'same-origin', cache: 'no-store',
        redirect: 'error',
        headers: body === undefined ? {} : { 'Content-Type': 'application/json', 'X-Mixyard-Token': token! },
        ...(serialized === undefined ? {} : { body: serialized }), signal: controller.signal,
      })
      const text = await response.text()
      if (epoch !== this.epoch) throw new StaleSessionError()
      if (text.length > 2_097_152) throw new Error('Service response exceeds the supported size.')
      let value: unknown
      try { value = JSON.parse(text) } catch { throw new Error(`Service returned unreadable JSON (HTTP ${response.status}): Invalid JSON. Refresh to reconnect.`) }
      if (!response.ok) {
        const error = this.apiError(response.status, value)
        if (response.status === 401 || response.status === 403) this.disconnect(`${error.code}: ${error.message}`)
        throw error
      }
      return value
    } catch (error) {
      if (epoch !== this.epoch && !(error instanceof ApiError)) throw new StaleSessionError()
      if (error instanceof TypeError || (error instanceof Error && error.name === 'AbortError')) { this.disconnect('Local service offline or timed out. Start mixyard-web, then Refresh. Local edits are kept.'); throw new Error(this.connectionError) }
      throw error
    } finally { clearTimeout(timeout); this.requests.delete(controller) }
  }
}

export type ApiClient = Pick<Api, keyof Api>
