import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import { HtmlView } from './HtmlView'

test('the deck iframe is sandboxed: scripts only, no top navigation or popups', () => {
  const html = renderToStaticMarkup(createElement(HtmlView, { url: 'mpc://localhost/a.html', version: 1, slide: 1, slideCount: 3, onSlide: () => {} }))
  const m = /<iframe[^>]*\ssandbox="([^"]*)"/.exec(html)
  expect(m).not.toBeNull()
  expect(m![1].split(/\s+/).sort()).toEqual(['allow-same-origin', 'allow-scripts'])
})
