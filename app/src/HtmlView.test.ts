import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import { HtmlView } from './HtmlView'

const props = { url: 'mpc://localhost/a.html', version: 1, deckIndex: 0, slide: 1, slideCount: 3, covered: false, onSlide: () => {} }

test('deck HTML is never framed in the app page: only a slot the deck webview is laid over', () => {
  const html = renderToStaticMarkup(createElement(HtmlView, props))
  expect(html).not.toMatch(/<iframe|<frame|<object|<embed/i)
  expect(html).toContain('class="deck-slot"')
  expect(html).not.toContain('mpc://')
})
