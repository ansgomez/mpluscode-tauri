import { describe, expect, test } from 'vitest'
import {
  applyReload,
  cacheBust,
  groupDecks,
  mostVisiblePage,
  nextDeck,
  nextSlide,
  pageIndex,
  pageLabel,
  prevDeck,
  prevSlide,
  slideFromFragment,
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
