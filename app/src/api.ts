// Thin wrappers over the Tauri commands and events (names and payloads as in src-tauri).

import { convertFileSrc, invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import { servePath, type BuildStatus, type DeckRect, type CourseSettings, type CourseView, type SlideView, type TurnEnded } from './state'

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
  /** Puts the context line on the clipboard (the backend writes it). */
  copyContext: () => invoke<void>('copy_context'),

  // The deck webview (HTML decks). In call order: a later call never overtakes an earlier one.
  // Loads and rectangles carry this page's epoch: after a reload the old page's late reports
  // are dropped by the backend.
  deckLoad: (url: string | null, slide: number) => inOrder(async () => invoke<void>('deck_load', { epoch: await pageEpoch(), url, slide })),
  deckGoto: (slide: number) => inOrder(() => invoke<void>('deck_goto', { slide })),
  deckBounds: (rect: DeckRect | null) => inOrder(async () => invoke<void>('deck_bounds', { epoch: await pageEpoch(), rect })),
}

let epoch: Promise<number> | null = null
/** This page's epoch, asked once (the backend counts main-page loads). */
function pageEpoch(): Promise<number> {
  epoch ??= invoke<number>('deck_epoch').catch((e) => {
    epoch = null
    throw e
  })
  return epoch
}

let deckQueue: Promise<unknown> = Promise.resolve()
/** Runs `f` after the deck calls before it have settled. */
function inOrder<T>(f: () => Promise<T>): Promise<T> {
  const p = deckQueue.then(f, f)
  deckQueue = p.catch(() => {})
  return p
}

/** The folder picked in the system dialog, or null. */
export async function pickFolder(): Promise<string | null> {
  const r = await open({ directory: true, multiple: false, title: 'Open a course, deck or PDF project' })
  return typeof r === 'string' ? r : null
}

/**
 * The `mpc` URL of a course file (served by the backend from below `serveRoot` only); null
 * outside it. Root-relative paths keep the deck's relative links (`../../toolkit/…`) working.
 * `convertFileSrc` gives the scheme's base in each platform's form (`mpc://localhost/`, or
 * `http://mpc.localhost/` on Windows).
 */
export function fileUrl(serveRoot: string, path: string): string | null {
  const rel = servePath(serveRoot, path)
  return rel === null ? null : convertFileSrc('', 'mpc') + rel
}

export interface Events {
  agentOutput: (chunk: string) => void
  agentExit: (code: number | null) => void
  turnEnded: (t: TurnEnded) => void
  fileChanged: (e: { deck_index: number }) => void
  courseChanged: (c: CourseView) => void
  buildStatus: (b: BuildStatus) => void
  hooksUnreachable: () => void
  hooksReachable: () => void
  /** The HTML deck moved to `slide` by itself (its slide beacon). */
  deckSlide: (e: { deck_index: number; slide: number }) => void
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
  on('deck-slide', h.deckSlide)
  on<null>('hooks-unreachable', h.hooksUnreachable && (() => h.hooksUnreachable!()))
  on<null>('hooks-reachable', h.hooksReachable && (() => h.hooksReachable!()))
  return () => pending.forEach((p) => p.then((u) => u()))
}
