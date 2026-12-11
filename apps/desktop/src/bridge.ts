import { readConnection } from './runtime.ts'
import type { ConnectionStatus } from './runtime.ts'
import type { Invoke } from './transport.ts'

export type ShellStatus = { schemaVersion: 1; connected: boolean; runtime: ConnectionStatus; trayCreated: boolean; platform: string; compact: boolean }
export type SessionSummary = { deviceId: string | null; authorityId: string | null; revision: number | null; displayName: string; connected: boolean; epoch: number }
export const inDesktopShell = '__TAURI_INTERNALS__' in window
export const nativeInvoke: Invoke = async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
  if (!inDesktopShell) throw new Error('This action requires the native desktop shell.')
  const bridge = (window as unknown as { __TAURI_INTERNALS__: { invoke: Invoke } }).__TAURI_INTERNALS__
  return bridge.invoke<T>(command, args)
}

// The native shell's OS: a pipewire-session backend is only valid on Linux.
let shellPlatform: string | undefined
export async function shellStatus(): Promise<ShellStatus | null> {
  if (!inDesktopShell) return null
  const status = await nativeInvoke<ShellStatus>('shell_status')
  if (status.schemaVersion !== 1 || typeof status.trayCreated !== 'boolean' || typeof status.platform !== 'string') throw new Error('Unsupported shell status.')
  shellPlatform = status.platform
  status.runtime = readConnection(status.runtime, status.platform)
  if (status.connected !== (status.runtime.phase === 'connected')) throw new Error('Inconsistent runtime connection state.')
  return status
}
export async function runtimeAction(action: 'connect_runtime' | 'disconnect_runtime', instance?: string): Promise<ConnectionStatus> {
  // Learn the platform first so a session backend is never accepted unchecked.
  const platform = shellPlatform ?? (await nativeInvoke<ShellStatus>('shell_status')).platform
  if (typeof platform !== 'string') throw new Error('Unsupported shell status.')
  return readConnection(await nativeInvoke(action, action === 'connect_runtime' ? { instance } : {}), platform)
}
export async function shellAction(action: 'hide_mixer' | 'quit_ui' | 'set_compact', compact?: boolean): Promise<void> {
  await nativeInvoke(action, action === 'set_compact' ? { compact } : undefined)
}
