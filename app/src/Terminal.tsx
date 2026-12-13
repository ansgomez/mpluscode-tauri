import { FitAddon } from '@xterm/addon-fit'
import { Terminal as XTerm, type ITheme } from '@xterm/xterm'
import '@xterm/xterm/css/xterm.css'
import { useEffect, useRef } from 'react'
import { api, subscribe } from './api'

/** A request to (re)start the agent: `seq` changes for each request. */
export interface AgentRequest {
  seq: number
  fresh: boolean
  /** Stop the running agent first (Restart / New session). */
  stop: boolean
}

const light: ITheme = { background: '#ffffff', foreground: '#1f2328', cursor: '#1f2328', selectionBackground: '#b6d6fd' }
const dark: ITheme = { background: '#1e1e1e', foreground: '#d4d4d4', cursor: '#d4d4d4', selectionBackground: '#264f78' }
const darkQuery = () => window.matchMedia('(prefers-color-scheme: dark)')

/** The agent's terminal: xterm.js on the backend pty. */
export function Terminal({ request, onRunning }: { request: AgentRequest | null; onRunning: (running: boolean) => void }) {
  const host = useRef<HTMLDivElement>(null)
  const term = useRef<XTerm | null>(null)
  const fit = useRef<FitAddon | null>(null)
  const running = useRef(onRunning)
  running.current = onRunning

  useEffect(() => {
    const t = new XTerm({
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, "DejaVu Sans Mono", monospace',
      fontSize: 13,
      cursorBlink: true,
      macOptionIsMeta: true,
      scrollback: 5000,
      theme: darkQuery().matches ? dark : light,
    })
    const f = new FitAddon()
    t.loadAddon(f)
    t.open(host.current!)
    term.current = t
    fit.current = f
    const safeFit = () => {
      try {
        f.fit()
      } catch {
        // not laid out yet
      }
    }
    safeFit()
    const input = t.onData((d) => void api.agentWrite(d).catch(() => {}))
    const resize = t.onResize(({ cols, rows }) => void api.agentResize(cols, rows).catch(() => {}))
    let timer: number | undefined
    const ro = new ResizeObserver(() => {
      window.clearTimeout(timer)
      timer = window.setTimeout(safeFit, 50)
    })
    ro.observe(host.current!)
    const mq = darkQuery()
    const theme = () => (t.options.theme = mq.matches ? dark : light)
    mq.addEventListener('change', theme)
    const unsubscribe = subscribe({
      agentOutput: (chunk) => t.write(chunk),
      agentExit: (code) => {
        t.write(`\r\n\x1b[2m[agent exited${code === null ? '' : ` with code ${code}`}; use Restart to start it again]\x1b[0m\r\n`)
        running.current(false)
      },
    })
    return () => {
      unsubscribe()
      ro.disconnect()
      mq.removeEventListener('change', theme)
      input.dispose()
      resize.dispose()
      t.dispose()
    }
  }, [])

  useEffect(() => {
    const t = term.current
    if (!request || !t) return
    let cancelled = false
    ;(async () => {
      if (request.stop) await api.agentStop().catch(() => {})
      if (cancelled) return
      t.reset()
      try {
        fit.current?.fit()
      } catch {
        // keep the last size
      }
      try {
        await api.agentStart(t.cols, t.rows, request.fresh)
        running.current(true)
        t.focus()
      } catch (e) {
        t.write(`\x1b[31mM+Code: ${String(e)}\x1b[0m\r\n`)
        running.current(false)
      }
    })()
    return () => {
      cancelled = true
    }
  }, [request])

  return <div className="terminal" ref={host} />
}
