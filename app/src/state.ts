// Pure UI state helpers (no React, no Tauri: tested with vitest).

// MARK: backend payloads (serde field names as sent by the Rust side)

export type CourseKind = 'marp' | 'pdf'

export interface DeckView {
  name: string
  group: string
  pdf: string
  html: string | null
  is_pdf_only: boolean
}

export interface CourseView {
  root: string
  kind: CourseKind
  decks: DeckView[]
  initial_deck: number
  /** The folder the viewer's `mpc` URLs are relative to. */
  serve_root: string
}

export interface SlideView {
  number: number
  title: string
  text: string
}

export interface TurnEnded {
  changed_decks: number[]
  /** [deck, slide] */
  jump: [number, number] | null
}

export type BuildState = 'queued' | 'running' | 'busy' | 'ok' | 'failed'

export interface BuildStatus {
  deck_index: number
  kind: string
  state: BuildState
  message: string
}

export interface CourseSettings {
  kind: CourseKind | null
  agent: 'claude' | 'generic'
  agent_command: string | null
  build_html: string | null
  build_pdf: string | null
  commit_only_when_asked: boolean
  root_override: string | null
  wsl_distro: string | null
  session_id: string | null
}

// MARK: sidebar

export interface Group {
  group: string
  /** Indices into the course's deck list. */
  decks: number[]
}

/** Decks grouped by `group` in first-appearance order; `order` is the sidebar order. */
export function groupDecks(decks: DeckView[]): { groups: Group[]; order: number[] } {
  const groups: Group[] = []
  decks.forEach((d, i) => {
    let g = groups.find((x) => x.group === d.group)
    if (!g) {
      g = { group: d.group, decks: [] }
      groups.push(g)
    }
    g.decks.push(i)
  })
  return { groups, order: groups.flatMap((g) => g.decks) }
}

export interface Target {
  deck: number
  slide: number | null
}

type Numbers = (deck: number) => number[]

function moveSlide(step: 1 | -1, order: number[], deck: number, slide: number | null, nums: Numbers): Target | null {
  const d = order.indexOf(deck)
  if (d < 0) return null
  const own = nums(deck)
  if (slide !== null) {
    const i = own.indexOf(slide)
    if (i >= 0 && i + step >= 0 && i + step < own.length) return { deck, slide: own[i + step] }
  } else if (step > 0 && own.length > 0) {
    return { deck, slide: own[0] }
  }
  const next = d + step
  if (next < 0 || next >= order.length) return null
  const target = order[next]
  const n = nums(target)
  return { deck: target, slide: (step > 0 ? n[0] : n[n.length - 1]) ?? null }
}

/** ↓: the next slide; past a deck's last slide the next deck's first (as Swift Sidebar.moveSlide). */
export function nextSlide(order: number[], deck: number, slide: number | null, nums: Numbers): Target | null {
  return moveSlide(1, order, deck, slide, nums)
}

/** ↑: the previous slide; before a deck's first slide the previous deck's last. */
export function prevSlide(order: number[], deck: number, slide: number | null, nums: Numbers): Target | null {
  return moveSlide(-1, order, deck, slide, nums)
}

function moveDeck(step: 1 | -1, order: number[], deck: number, nums: Numbers): Target | null {
  const i = order.indexOf(deck)
  if (i < 0 || i + step < 0 || i + step >= order.length) return null
  const target = order[i + step]
  return { deck: target, slide: nums(target)[0] ?? null }
}

/** ⌥↓: the next deck (its first slide); null at the end. */
export function nextDeck(order: number[], deck: number, nums: Numbers): Target | null {
  return moveDeck(1, order, deck, nums)
}

/** ⌥↑: the previous deck (its first slide); null at the start. */
export function prevDeck(order: number[], deck: number, nums: Numbers): Target | null {
  return moveDeck(-1, order, deck, nums)
}

/** Sidebar text of a PDF project entry (as Swift AppModel). */
export function pageLabel(count: number | null | undefined): string {
  if (count === null || count === undefined) return 'not built'
  return count === 1 ? '1 page' : `${count} pages`
}

// MARK: viewer

/** The document the viewer shows, its page count and current page index (0-based). */
export interface Shown<D> {
  doc: D | null
  pageCount: number
  page: number
}

export type LoadResult<D> = { ok: true; doc: D; pageCount: number } | { ok: false; error: string }

/**
 * The viewer state after a (re)load. A failed load (a PDF being rewritten, truncated) keeps the
 * previous document and page; a successful one replaces the document and keeps the page,
 * clamped to the new document.
 */
export function applyReload<D>(prev: Shown<D>, result: LoadResult<D>): Shown<D> & { error: string | null } {
  if (!result.ok) return { ...prev, error: result.error }
  const page = result.pageCount > 0 ? Math.min(Math.max(prev.page, 0), result.pageCount - 1) : 0
  return { doc: result.doc, pageCount: result.pageCount, page, error: null }
}

/** The PDF page index showing `slide` (1-based), clamped; null for an empty document. */
export function pageIndex(slide: number, pageCount: number): number | null {
  if (pageCount <= 0) return null
  return Math.min(Math.max(slide - 1, 0), pageCount - 1)
}

/** The slide a Marp fragment names (`#4`, `4`, `#4.2`), clamped; null when none. */
export function slideFromFragment(fragment: string | null | undefined, slideCount: number): number | null {
  if (slideCount <= 0 || !fragment) return null
  const m = /^#?(\d+)/.exec(fragment)
  if (!m) return null
  return Math.min(Math.max(parseInt(m[1], 10), 1), slideCount)
}

/**
 * The page filling most of the view; ties (within 1%) go to the earlier page, except at the
 * end of the document where the later one wins (as Swift SlideNavigation.mostVisiblePage).
 */
export function mostVisiblePage(visible: { index: number; area: number }[], atEnd = false): number | null {
  let best: { index: number; area: number } | null = null
  for (const v of visible) {
    if (v.area <= 0) continue
    if (best) {
      const tie = Math.abs(best.area - v.area) <= 0.01 * Math.max(best.area, v.area)
      if (!tie && best.area > v.area) continue
      if (tie && (atEnd ? best.index > v.index : best.index < v.index)) continue
    }
    best = v
  }
  return best ? best.index : null
}

/** `url` with a cache-busting `v` query parameter. */
export function cacheBust(url: string, version: number): string {
  return `${url}${url.includes('?') ? '&' : '?'}v=${version}`
}

/** The slide the HTML deck reports through its beacon (`deck-slide`), clamped; null if none. */
export function beaconSlide(n: number, slideCount: number): number | null {
  if (!Number.isInteger(n) || n < 1) return null
  return slideFromFragment(String(n), slideCount)
}

/** Where the deck webview goes: the viewer area in CSS pixels (relative to the main page). */
export interface DeckRect {
  x: number
  y: number
  width: number
  height: number
}

/** The deck rectangle for the viewer's box; null (hidden) when covered, missing or empty. */
export function deckRect(box: { left: number; top: number; width: number; height: number } | null, covered: boolean): DeckRect | null {
  if (covered || !box || box.width <= 0 || box.height <= 0) return null
  return { x: box.left, y: box.top, width: box.width, height: box.height }
}

/** Both null, or the same rectangle. */
export function sameDeckRect(a: DeckRect | null, b: DeckRect | null): boolean {
  if (a === null || b === null) return a === b
  return a.x === b.x && a.y === b.y && a.width === b.width && a.height === b.height
}

/** `f` called once, with the last arguments, `ms` after the last call; `cancel` drops it. */
export function debounce<A extends unknown[]>(f: (...args: A) => void, ms: number): ((...args: A) => void) & { cancel: () => void } {
  let timer: ReturnType<typeof setTimeout> | null = null
  const cancel = () => {
    if (timer !== null) clearTimeout(timer)
    timer = null
  }
  const d = (...args: A) => {
    cancel()
    timer = setTimeout(() => {
      timer = null
      f(...args)
    }, ms)
  }
  return Object.assign(d, { cancel })
}

/**
 * The page a (re)loaded document of `pageCount` pages opens at: the pending jump if there is one,
 * else the current page, clamped. A jump past the end shows the last page and stays pending
 * (`jumpDone` false): the agent's turn added slides whose PDF is not rebuilt yet.
 */
export function landing(page: number, jump: number | null, pageCount: number): { page: number; jumpDone: boolean } {
  const clamp = (p: number) => (pageCount > 0 ? Math.min(Math.max(p, 0), pageCount - 1) : 0)
  if (jump === null) return { page: clamp(page), jumpDone: true }
  return { page: clamp(jump), jumpDone: jump < pageCount }
}

/** The `mpc` URL path of `path` (below the serve root, segments encoded); null outside it. */
export function servePath(root: string, path: string): string | null {
  const split = (p: string) => p.split(/[\\/]+/).filter((s) => s !== '')
  const r = split(root)
  const p = split(path)
  if (p.length <= r.length || r.some((s, i) => s !== p[i])) return null
  return p
    .slice(r.length)
    .map((s) => encodeURIComponent(s))
    .join('/')
}

// MARK: status and notices

/** The viewer's build status line. The backend's failure message may already start with
 * "build failed (exit N): …" (a missing command or browser); it is not repeated. */
export function buildStatusText(b: BuildStatus | undefined): string {
  if (!b) return ''
  const kind = b.kind.toUpperCase()
  switch (b.state) {
    case 'queued':
      return `${kind} build queued`
    case 'running':
      return `Building ${kind}…`
    case 'busy':
      return b.message || 'Machine busy, retrying…'
    case 'ok':
      return `${kind} built`
    case 'failed':
      if (b.message.startsWith('build failed')) return `${kind} ${b.message}`
      return `${kind} build failed${b.message ? `: ${b.message}` : ''}`
  }
}

export const HOOKS_UNREACHABLE_NOTICE =
  "Claude's hooks did not answer. M+Code now ends a turn after 3 s without file changes."

/** The notice after `hooks-reachable`: the hooks-unreachable notice goes, any other stays. */
export function noticeAfterHooksReachable(notice: string | null): string | null {
  return notice === HOOKS_UNREACHABLE_NOTICE ? null : notice
}
