// Thin wrappers over the Tauri commands and events (names and payloads as in src-tauri).

import { convertFileSrc, invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import type { BuildStatus, CourseSettings, CourseView, SlideView, TurnEnded } from './state'

// Command arguments are camelCase on this side (Tauri maps them to the Rust snake_case names).

export const api = {
  agentStart: (cols: number, rows: number, fresh: boolean) => invoke<void>('agent_start', { cols, rows, fresh }),
  agentWrite: (data: string) => invoke<void>('agent_write', { data }),
  agentResize: (cols: number, rows: number) => invoke<void>('agent_resize', { cols, rows }),
  agentStop: () => invoke<void>('agent_stop'),

  openFolder: (path: string) => invoke<CourseView>('open_folder', { path }),
  recentFolders: () => invoke<string[]>('recent_folders'),
  getSettings: () => invoke<CourseSettings>('get_settings'),
  setSettings: (settings: CourseSettings) => invoke<void>('set_settings', { settings }),
  select: (deckIndex: number | null, slide: number | null) => invoke<void>('select', { deckIndex, slide }),
  deckSlides: (deckIndex: number) => invoke<SlideView[]>('deck_slides', { deckIndex }),

  rebuild: (deckIndex: number) => invoke<void>('rebuild', { deckIndex }),
  buildLog: () => invoke<string>('build_log'),
  copyContext: () => invoke<string>('copy_context'),
}

/** The folder picked in the system dialog, or null. */
export async function pickFolder(): Promise<string | null> {
  const r = await open({ directory: true, multiple: false, title: 'Open a course, deck or PDF project' })
  return typeof r === 'string' ? r : null
}

/** URL of a course file for the viewer (asset protocol). */
export const fileUrl = (path: string) => convertFileSrc(path)

export interface Events {
  agentOutput: (chunk: string) => void
  agentExit: (code: number | null) => void
  turnEnded: (t: TurnEnded) => void
  fileChanged: (e: { deck_index: number }) => void
  courseChanged: (c: CourseView) => void
  buildStatus: (b: BuildStatus) => void
  hooksUnreachable: () => void
}

/** Subscribes to the given events; the returned function unsubscribes. */
export function subscribe(h: Partial<Events>): () => void {
  const pending: Promise<UnlistenFn>[] = []
  const on = <T>(name: string, f?: (p: T) => void) => {
    if (f) pending.push(listen<T>(name, (e) => f(e.payload)))
  }
  on('agent-output', h.agentOutput)
  on('agent-exit', h.agentExit)
  on('turn-ended', h.turnEnded)
  on('file-changed', h.fileChanged)
  on('course-changed', h.courseChanged)
  on('build-status', h.buildStatus)
  on<null>('hooks-unreachable', h.hooksUnreachable && (() => h.hooksUnreachable!()))
  return () => pending.forEach((p) => p.then((u) => u()))
}
