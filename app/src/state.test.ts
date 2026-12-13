import { describe, expect, test, vi } from 'vitest'
import {
  applyReload,
  buildStatusText,
  cacheBust,
  HOOKS_UNREACHABLE_NOTICE,
  noticeAfterHooksReachable,
  groupDecks,
  landing,
  servePath,
  beaconSlide,
  debounce,
  deckRect,
  sameDeckRect,
  mostVisiblePage,
  nextDeck,
  nextSlide,
  pageIndex,
  pageLabel,
  prevDeck,
  prevSlide,
  slideFromFragment,
  type BuildStatus,
  type DeckView,
  type Shown,
} from './state'

// Decks 0, 1, 2 in this order; 0 has slides 1-2, 1 has none, 2 has 1-3 (as Swift SidebarTests).
const nums = (d: number): number[] => [[1, 2], [], [1, 2, 3]][d] ?? []
const order = [0, 1, 2]

describe('slide moves (as Swift Sidebar.moveSlide)', () => {
  test('within a deck', () => {
    expect(nextSlide(order, 0, 1, nums)).toEqual({ deck: 0, slide: 2 })
    expect(prevSlide(order, 2, 2, nums)).toEqual({ deck: 2, slide: 1 })
  })
  test('past the last slide: next deck, entered without slide when it has none', () => {
    expect(nextSlide(order, 0, 2, nums)).toEqual({ deck: 1, slide: null })
    expect(nextSlide(order, 1, null, nums)).toEqual({ deck: 2, slide: 1 })
  })
  test('before the first slide: previous deck', () => {
    expect(prevSlide(order, 2, 1, nums)).toEqual({ deck: 1, slide: null })
    expect(prevSlide([0, 2], 2, 1, nums)).toEqual({ deck: 0, slide: 2 })
  })
  test('nil at both ends of the course', () => {
    expect(prevSlide(order, 0, 1, nums)).toBeNull()
    expect(nextSlide(order, 2, 3, nums)).toBeNull()
  })
  test('a deck selected without a slide enters its first slide going down', () => {
    expect(nextSlide(order, 0, null, nums)).toEqual({ deck: 0, slide: 1 })
  })
  test('unknown deck', () => {
    expect(nextSlide(order, 7, 1, nums)).toBeNull()
  })
  test('navigation order is the sidebar order, not the index order', () => {
    expect(nextSlide([2, 0], 2, 3, nums)).toEqual({ deck: 0, slide: 1 })
  })
})

describe('deck moves (as Swift Sidebar.moveDeck)', () => {
  test('clamped at the ends, first slide of the target', () => {
    expect(nextDeck([0, 2], 0, nums)).toEqual({ deck: 2, slide: 1 })
    expect(prevDeck([0, 2], 2, nums)).toEqual({ deck: 0, slide: 1 })
    expect(prevDeck([0, 2], 0, nums)).toBeNull()
    expect(nextDeck([0, 2], 2, nums)).toBeNull()
    expect(nextDeck(order, 0, nums)).toEqual({ deck: 1, slide: null })
  })
})

describe('groupDecks', () => {
  const d = (name: string, group: string): DeckView => ({ name, group, pdf: `${name}.pdf`, html: null, is_pdf_only: false })
  test('groups in first-appearance order; navigation order follows the groups', () => {
    const g = groupDecks([d('a', 'g'), d('b', 'h'), d('c', 'g')])
    expect(g.groups).toEqual([
      { group: 'g', decks: [0, 2] },
      { group: 'h', decks: [1] },
    ])
    expect(g.order).toEqual([0, 2, 1])
  })
})

describe('applyReload (Review Focus 4)', () => {
  const prev: Shown<string> = { doc: 'old', pageCount: 10, page: 7 }
  test('a failed load (truncated file) keeps the previous document and page', () => {
    const r = applyReload(prev, { ok: false, error: 'Invalid PDF structure' })
    expect(r.doc).toBe('old')
    expect(r.page).toBe(7)
    expect(r.pageCount).toBe(10)
    expect(r.error).toBe('Invalid PDF structure')
  })
  test('a successful load replaces the document and keeps the page', () => {
    const r = applyReload(prev, { ok: true, doc: 'new', pageCount: 12 })
    expect(r).toEqual({ doc: 'new', pageCount: 12, page: 7, error: null })
  })
  test('the page is clamped to the new document', () => {
    expect(applyReload(prev, { ok: true, doc: 'new', pageCount: 3 }).page).toBe(2)
    expect(applyReload(prev, { ok: true, doc: 'new', pageCount: 0 }).page).toBe(0)
  })
  test('a failed first load has no document', () => {
    const r = applyReload({ doc: null, pageCount: 0, page: 0 }, { ok: false, error: 'missing' })
    expect(r.doc).toBeNull()
    expect(r.error).toBe('missing')
  })
})

describe('pageLabel (as Swift AppModel.pageLabel)', () => {
  test('page counts and not built', () => {
    expect(pageLabel(undefined)).toBe('not built')
    expect(pageLabel(null)).toBe('not built')
    expect(pageLabel(1)).toBe('1 page')
    expect(pageLabel(12)).toBe('12 pages')
  })
})

describe('slide navigation (as Swift SlideNavigation)', () => {
  test('pageIndex clamps', () => {
    expect(pageIndex(1, 5)).toBe(0)
    expect(pageIndex(9, 5)).toBe(4)
    expect(pageIndex(0, 5)).toBe(0)
    expect(pageIndex(3, 0)).toBeNull()
  })
  test('slideFromFragment', () => {
    expect(slideFromFragment('#4', 10)).toBe(4)
    expect(slideFromFragment('4.2', 10)).toBe(4)
    expect(slideFromFragment('#40', 10)).toBe(10)
    expect(slideFromFragment('#x', 10)).toBeNull()
    expect(slideFromFragment('', 10)).toBeNull()
    expect(slideFromFragment('#3', 0)).toBeNull()
  })
  test('mostVisiblePage: largest area; ties go to the earlier page, at the end to the later', () => {
    expect(mostVisiblePage([{ index: 0, area: 10 }, { index: 1, area: 50 }])).toBe(1)
    expect(mostVisiblePage([{ index: 2, area: 100 }, { index: 3, area: 100.5 }])).toBe(2)
    expect(mostVisiblePage([{ index: 2, area: 100 }, { index: 3, area: 100.5 }], true)).toBe(3)
    expect(mostVisiblePage([{ index: 0, area: 0 }])).toBeNull()
    expect(mostVisiblePage([])).toBeNull()
  })
  test('cacheBust adds a query', () => {
    expect(cacheBust('asset://x/a.pdf', 5)).toBe('asset://x/a.pdf?v=5')
    expect(cacheBust('http://asset.localhost/a.pdf?x=1', 5)).toBe('http://asset.localhost/a.pdf?x=1&v=5')
  })
})

describe('HTML deck view (child webview over the viewer)', () => {
  test('a slide the deck reports (its beacon) is clamped to the deck', () => {
    expect(beaconSlide(4, 10)).toBe(4)
    expect(beaconSlide(40, 10)).toBe(10)
    expect(beaconSlide(0, 10)).toBeNull()
    expect(beaconSlide(2.5, 10)).toBeNull()
    expect(beaconSlide(3, 0)).toBeNull()
  })
  test('the viewer rectangle is reported, or null when hidden', () => {
    const box = { left: 261, top: 64.5, width: 640, height: 480 }
    expect(deckRect(box, false)).toEqual({ x: 261, y: 64.5, width: 640, height: 480 })
    // A dialog or menu over the viewer, no element, or an empty box: hidden.
    expect(deckRect(box, true)).toBeNull()
    expect(deckRect(null, false)).toBeNull()
    expect(deckRect({ ...box, width: 0 }, false)).toBeNull()
    expect(deckRect({ ...box, height: 0 }, false)).toBeNull()
  })
  test('unchanged rectangles are not reported again', () => {
    const a = { x: 1, y: 2, width: 3, height: 4 }
    expect(sameDeckRect(a, { ...a })).toBe(true)
    expect(sameDeckRect(null, null)).toBe(true)
    expect(sameDeckRect(a, null)).toBe(false)
    expect(sameDeckRect(null, a)).toBe(false)
    expect(sameDeckRect(a, { ...a, width: 5 })).toBe(false)
    expect(sameDeckRect(a, { ...a, x: 0 })).toBe(false)
  })
  test('debounce: one call with the last arguments after a quiet period; cancel drops it', () => {
    vi.useFakeTimers()
    try {
      const calls: number[] = []
      const d = debounce((n: number) => calls.push(n), 30)
      d(1)
      d(2)
      vi.advanceTimersByTime(29)
      d(3)
      vi.advanceTimersByTime(29)
      expect(calls).toEqual([])
      vi.advanceTimersByTime(1)
      expect(calls).toEqual([3])
      d(4)
      d.cancel()
      vi.advanceTimersByTime(100)
      expect(calls).toEqual([3])
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('landing: where a (re)loaded document opens', () => {
  test('a jump to page 12 (index 11) lands there once the new document has 12 pages', () => {
    // The turn added slides: the old document had 10 pages, the new one has 12.
    expect(landing(9, 11, 12)).toEqual({ page: 11, jumpDone: true })
  })
  test('a jump past the end of a document waits (shows the last page)', () => {
    expect(landing(3, 11, 10)).toEqual({ page: 9, jumpDone: false })
  })
  test('without a jump the page is kept, clamped', () => {
    expect(landing(5, null, 12)).toEqual({ page: 5, jumpDone: true })
    expect(landing(5, null, 3)).toEqual({ page: 2, jumpDone: true })
    expect(landing(5, null, 0)).toEqual({ page: 0, jumpDone: true })
  })
})

describe('servePath: mpc URL path of a course file', () => {
  test('relative to the serve root, each segment encoded', () => {
    expect(servePath('/c/course', '/c/course/l/a/a deck.pdf')).toBe('l/a/a%20deck.pdf')
    expect(servePath('/c/course/', '/c/course/x#1.html')).toBe('x%231.html')
    expect(servePath('C:\\Users\\Jörg\\Kurs 1', 'C:\\Users\\Jörg\\Kurs 1\\l\\a.pdf')).toBe('l/a.pdf')
  })
  test('null outside the root (also for a sibling with the same prefix)', () => {
    expect(servePath('/c/course', '/c/other/a.pdf')).toBeNull()
    expect(servePath('/c/course', '/c/course2/a.pdf')).toBeNull()
    expect(servePath('/c/course', '/c/course')).toBeNull()
  })
})

describe('build status line', () => {
  const b = (state: BuildStatus['state'], message = ''): BuildStatus => ({ deck_index: 0, kind: 'pdf', state, message })
  test('a failure names the missing command once, without repeating "build failed"', () => {
    const msg = 'build failed (exit 127): command not found — install it (inside WSL on Windows) or set the command in Settings'
    expect(buildStatusText(b('failed', msg))).toBe(
      'PDF build failed (exit 127): command not found — install it (inside WSL on Windows) or set the command in Settings',
    )
    expect(buildStatusText(b('failed', 'cancelled'))).toBe('PDF build failed: cancelled')
    expect(buildStatusText(b('failed'))).toBe('PDF build failed')
  })
  test('other states', () => {
    expect(buildStatusText(undefined)).toBe('')
    expect(buildStatusText(b('queued'))).toBe('PDF build queued')
    expect(buildStatusText(b('running'))).toBe('Building PDF…')
    expect(buildStatusText(b('busy'))).toBe('Machine busy, retrying…')
    expect(buildStatusText(b('ok'))).toBe('PDF built')
  })
})

describe('hooks notice', () => {
  test('hooks-reachable clears the hooks-unreachable notice only', () => {
    expect(noticeAfterHooksReachable(HOOKS_UNREACHABLE_NOTICE)).toBeNull()
    expect(noticeAfterHooksReachable('Context copied.')).toBe('Context copied.')
    expect(noticeAfterHooksReachable(null)).toBeNull()
  })
})
