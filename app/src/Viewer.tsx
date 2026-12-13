import { HtmlView } from './HtmlView'
import { PdfView, type Jump } from './PdfView'
import { buildStatusText, type BuildStatus, type DeckView } from './state'

export type Mode = 'pdf' | 'html'

interface Props {
  deck: DeckView
  /** The deck's index in the course. */
  deckIndex: number
  /** A dialog or menu lies over the viewer (the HTML deck view must hide). */
  covered: boolean
  mode: Mode
  onMode: (m: Mode) => void
  slide: number | null
  slideCount: number
  version: (path: string) => number
  /** The `mpc` URL of a course file. */
  url: (path: string) => string | null
  jump: Jump | null
  build: BuildStatus | undefined
  onPage: (index: number) => void
  /** The HTML deck moved to `slide` by itself. */
  onHtmlSlide: (slide: number) => void
  onPageCount: (count: number | null) => void
  onRebuild: () => void
  onLog: () => void
}

/** The deck's PDF or HTML, with the PDF | HTML switch (Marp decks) and the build status line. */
export function Viewer({ deck, deckIndex, covered, mode, onMode, slide, slideCount, version, url, jump, build, onPage, onHtmlSlide, onPageCount, onRebuild, onLog }: Props) {
  const html = !deck.is_pdf_only && deck.html ? deck.html : null
  const showHtml = mode === 'html' && html !== null
  return (
    <div className="viewer">
      <div className="viewer-bar">
        {html !== null && (
          <div className="segmented" role="tablist">
            <button className={!showHtml ? 'on' : ''} onClick={() => onMode('pdf')}>
              PDF
            </button>
            <button className={showHtml ? 'on' : ''} onClick={() => onMode('html')}>
              HTML
            </button>
          </div>
        )}
        <span className="deck-title">{deck.name}</span>
        <span className="spacer" />
        {slide !== null && slideCount > 0 && (
          <span className="slide-pos">
            {slide} / {slideCount}
          </span>
        )}
      </div>
      <div className="viewer-body">
        {showHtml ? (
          <HtmlView
            url={url(html)}
            version={version(html)}
            deckIndex={deckIndex}
            slide={slide ?? 1}
            slideCount={slideCount}
            covered={covered}
            onSlide={onHtmlSlide}
          />
        ) : (
          <PdfView url={url(deck.pdf)} version={version(deck.pdf)} jump={jump} onPage={onPage} onPageCount={onPageCount} />
        )}
      </div>
      <div className={`status-line${build?.state === 'failed' ? ' failed' : ''}`}>
        <span className="status-text">{buildStatusText(build)}</span>
        <span className="spacer" />
        {!deck.is_pdf_only && <button onClick={onRebuild}>Rebuild</button>}
        <button onClick={onLog}>Build log</button>
      </div>
    </div>
  )
}
