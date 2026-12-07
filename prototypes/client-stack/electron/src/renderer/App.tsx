import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent
} from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import {
  buildStreamPayload,
  createMulberry32,
  generateHistoryMessages,
  type TimelineMessage
} from './mock'
import { TimelineRow } from './components/TimelineRow'
import { HudOverlay, type HudSnapshot } from './components/HudOverlay'

const STREAM_PAYLOAD = buildStreamPayload()
const STREAM_INTERVAL_MS = 1000 / 60
const FRAME_WINDOW_MS = 2000
const INPUT_HISTORY_LIMIT = 50
const SCROLL_TEST_DURATION_MS = 10000

interface FrameSample {
  ts: number
  dt: number
}

function percentile95(values: readonly number[]): number {
  if (values.length === 0) return 0
  const sorted = [...values].sort((a, b) => a - b)
  const idx = Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95))
  return sorted[idx]
}

function average(values: readonly number[]): number {
  if (values.length === 0) return 0
  let sum = 0
  for (const v of values) sum += v
  return sum / values.length
}

export function App() {
  const [messages, setMessages] = useState<TimelineMessage[]>(() =>
    generateHistoryMessages(2000, 42)
  )
  const [composerValue, setComposerValue] = useState('')
  const [sendSeq, setSendSeq] = useState(0)
  const [streamingId, setStreamingId] = useState<string | null>(null)
  const [streamTick, setStreamTick] = useState(0)
  const [isScrollTesting, setIsScrollTesting] = useState(false)
  const [hudVisible, setHudVisible] = useState(true)
  const [hudSnapshot, setHudSnapshot] = useState<HudSnapshot>({
    startupMs: null,
    rssAllProcsMb: null,
    frameAvgMs: 0,
    frameP95Ms: 0,
    frameMaxMs: 0,
    framesOver33Ms: 0,
    inputLastMs: null,
    inputAvgMs: null,
    inputP95Ms: null,
    streamCharsPerSec: 0
  })

  const scrollRef = useRef<HTMLDivElement | null>(null)
  const stickToBottomRef = useRef(true)
  const isProgrammaticScrollRef = useRef(false)
  const nextIdRef = useRef(2000)

  // Stream state refs
  const streamTimerRef = useRef<number | null>(null)
  const streamOffsetRef = useRef(0)
  const streamLastCommittedRef = useRef(0)
  const streamRenderedCharsRef = useRef(0)

  // Scroll test ref
  const scrollTestRafRef = useRef<number | null>(null)

  // Metrics refs
  const startupMsRef = useRef<number | null>(null)
  const frameSamplesRef = useRef<FrameSample[]>([])
  const inputLatenciesRef = useRef<number[]>([])
  const pendingKeydownTsRef = useRef<number | null>(null)
  const lastHudSampleTsRef = useRef<number>(performance.now())

  const virtualizer = useVirtualizer({
    count: messages.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 140,
    overscan: 6
  })

  // Measure startup ms: main process start -> first rAF with timeline mounted
  useEffect(() => {
    let cancelled = false
    const rafId = requestAnimationFrame(() => {
      const firstPaintMs = Date.now()
      void window.protoApi.getMainStartMs().then((mainStartMs) => {
        if (!cancelled) {
          startupMsRef.current = Math.max(0, firstPaintMs - mainStartMs)
        }
      })
    })
    return () => {
      cancelled = true
      cancelAnimationFrame(rafId)
    }
  }, [])

  // Start scrolled at the bottom of the 2,000-message history
  useEffect(() => {
    const rafId = requestAnimationFrame(() => {
      virtualizer.scrollToIndex(messages.length - 1, { align: 'end' })
    })
    return () => cancelAnimationFrame(rafId)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // F2 toggles HUD
  useEffect(() => {
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'F2') {
        e.preventDefault()
        setHudVisible((prev) => !prev)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [])

  // Continuous rAF frame-time sampler
  useEffect(() => {
    let prev = performance.now()
    let rafId = 0

    const loop = (now: number) => {
      const dt = now - prev
      prev = now
      const samples = frameSamplesRef.current
      samples.push({ ts: now, dt })
      const cutoff = now - FRAME_WINDOW_MS
      while (samples.length > 0 && samples[0].ts < cutoff) {
        samples.shift()
      }
      rafId = requestAnimationFrame(loop)
    }

    rafId = requestAnimationFrame(loop)
    return () => cancelAnimationFrame(rafId)
  }, [])

  // 1-second HUD updater
  useEffect(() => {
    let cancelled = false

    const updateHud = async () => {
      const now = performance.now()
      const elapsedSec = Math.max(0.1, (now - lastHudSampleTsRef.current) / 1000)
      lastHudSampleTsRef.current = now

      const renderedChars = streamRenderedCharsRef.current
      streamRenderedCharsRef.current = 0

      const deltas = frameSamplesRef.current.map((s) => s.dt)
      let frameMax = 0
      let over33 = 0
      for (const d of deltas) {
        if (d > frameMax) frameMax = d
        if (d > 33) over33 += 1
      }

      const inputs = inputLatenciesRef.current
      const inputLast = inputs.length > 0 ? inputs[inputs.length - 1] : null
      const inputAvg = inputs.length > 0 ? average(inputs) : null
      const inputP95 = inputs.length > 0 ? percentile95(inputs) : null

      let rssMb: number | null = null
      try {
        rssMb = await window.protoApi.getMemoryMb()
      } catch {
        rssMb = null
      }
      if (cancelled) return

      setHudSnapshot({
        startupMs: startupMsRef.current,
        rssAllProcsMb: rssMb,
        frameAvgMs: average(deltas),
        frameP95Ms: percentile95(deltas),
        frameMaxMs: frameMax,
        framesOver33Ms: over33,
        inputLastMs: inputLast,
        inputAvgMs: inputAvg,
        inputP95Ms: inputP95,
        streamCharsPerSec: renderedChars / elapsedSec
      })
    }

    void updateHud()
    const timer = window.setInterval(() => {
      void updateHud()
    }, 1000)

    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [])

  // Measure input latency: keydown timestamp -> next rAF after React state commit
  useEffect(() => {
    const downTs = pendingKeydownTsRef.current
    if (downTs === null) return
    pendingKeydownTsRef.current = null

    const rafId = requestAnimationFrame(() => {
      const latency = performance.now() - downTs
      const buf = inputLatenciesRef.current
      buf.push(latency)
      if (buf.length > INPUT_HISTORY_LIMIT) {
        buf.shift()
      }
    })
    return () => cancelAnimationFrame(rafId)
  }, [composerValue, sendSeq])

  // Track rendered stream chars and sticky auto-scroll after commit
  useEffect(() => {
    const delta = streamOffsetRef.current - streamLastCommittedRef.current
    if (delta > 0) {
      streamRenderedCharsRef.current += delta
      streamLastCommittedRef.current = streamOffsetRef.current
    }

    if (streamingId && stickToBottomRef.current && !isScrollTesting) {
      const el = scrollRef.current
      if (el) {
        isProgrammaticScrollRef.current = true
        el.scrollTop = el.scrollHeight
        requestAnimationFrame(() => {
          isProgrammaticScrollRef.current = false
        })
      }
    }
  }, [streamTick, streamingId, isScrollTesting])

  const stopStream = useCallback(() => {
    if (streamTimerRef.current !== null) {
      window.clearInterval(streamTimerRef.current)
      streamTimerRef.current = null
    }
    setStreamingId(null)
  }, [])

  const startStream = useCallback(() => {
    stopStream()

    const msgId = `msg-${nextIdRef.current++}`
    const rng = createMulberry32(42 + nextIdRef.current)
    streamOffsetRef.current = 0
    streamLastCommittedRef.current = 0
    stickToBottomRef.current = true

    setMessages((prev) => [
      ...prev,
      { id: msgId, role: 'agent', markdown: '' }
    ])
    setStreamingId(msgId)

    requestAnimationFrame(() => {
      const el = scrollRef.current
      if (el) {
        el.scrollTop = el.scrollHeight
      }
    })

    streamTimerRef.current = window.setInterval(() => {
      const chunkLen = 3 + Math.floor(rng() * 10) // 3..12 chars
      const nextOffset = Math.min(
        STREAM_PAYLOAD.length,
        streamOffsetRef.current + chunkLen
      )
      streamOffsetRef.current = nextOffset
      const slice = STREAM_PAYLOAD.slice(0, nextOffset)

      setMessages((prev) => {
        const idx = prev.findIndex((m) => m.id === msgId)
        if (idx === -1) return prev
        const next = [...prev]
        next[idx] = { ...prev[idx], markdown: slice }
        return next
      })
      setStreamTick((t) => t + 1)

      if (nextOffset >= STREAM_PAYLOAD.length) {
        stopStream()
      }
    }, STREAM_INTERVAL_MS)
  }, [stopStream])

  useEffect(() => {
    return () => {
      if (streamTimerRef.current !== null) {
        window.clearInterval(streamTimerRef.current)
      }
      if (scrollTestRafRef.current !== null) {
        cancelAnimationFrame(scrollTestRafRef.current)
      }
    }
  }, [])

  const handleScroll = useCallback(() => {
    if (isProgrammaticScrollRef.current || isScrollTesting) return
    const el = scrollRef.current
    if (!el) return
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight
    stickToBottomRef.current = distFromBottom < 48
  }, [isScrollTesting])

  const toggleScrollTest = useCallback(() => {
    if (scrollTestRafRef.current !== null) {
      cancelAnimationFrame(scrollTestRafRef.current)
      scrollTestRafRef.current = null
      setIsScrollTesting(false)
      return
    }

    const el = scrollRef.current
    if (!el) return

    stickToBottomRef.current = false
    setIsScrollTesting(true)
    const startTime = performance.now()
    const half = SCROLL_TEST_DURATION_MS / 2

    const step = (now: number) => {
      const elapsed = now - startTime
      const targetEl = scrollRef.current
      if (!targetEl || elapsed >= SCROLL_TEST_DURATION_MS) {
        if (targetEl) {
          targetEl.scrollTop = targetEl.scrollHeight - targetEl.clientHeight
        }
        scrollTestRafRef.current = null
        setIsScrollTesting(false)
        return
      }

      const maxScroll = Math.max(0, targetEl.scrollHeight - targetEl.clientHeight)
      if (elapsed < half) {
        const t = elapsed / half
        targetEl.scrollTop = maxScroll * (1 - t)
      } else {
        const t = (elapsed - half) / half
        targetEl.scrollTop = maxScroll * t
      }

      scrollTestRafRef.current = requestAnimationFrame(step)
    }

    scrollTestRafRef.current = requestAnimationFrame(step)
  }, [])

  const sendUserMessage = useCallback(() => {
    const text = composerValue.trim()
    if (!text) return

    const userMsg: TimelineMessage = {
      id: `msg-${nextIdRef.current++}`,
      role: 'user',
      markdown: text
    }

    setMessages((prev) => [...prev, userMsg])
    setComposerValue('')
    setSendSeq((s) => s + 1)
    startStream()
  }, [composerValue, startStream])

  const handleComposerKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    pendingKeydownTsRef.current = performance.now()

    if (e.ctrlKey && e.key === 'Enter' && composerValue.length === 0) {
      e.preventDefault()
      setSendSeq((s) => s + 1)
      startStream()
      return
    }

    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault()
      sendUserMessage()
    }
  }

  const virtualItems = virtualizer.getVirtualItems()

  return (
    <div className="app-shell">
      <HudOverlay visible={hudVisible} snapshot={hudSnapshot} />

      <main
        ref={scrollRef}
        className="timeline-viewport"
        onScroll={handleScroll}
        aria-label="Timeline"
      >
        <div
          className="timeline-inner"
          style={{ height: `${virtualizer.getTotalSize()}px` }}
        >
          {virtualItems.map((virtualRow) => {
            const msg = messages[virtualRow.index]
            return (
              <div
                key={msg.id}
                data-index={virtualRow.index}
                ref={virtualizer.measureElement}
                className="timeline-row"
                style={{
                  transform: `translateY(${virtualRow.start}px)`
                }}
              >
                <TimelineRow
                  message={msg}
                  isStreaming={msg.id === streamingId}
                />
              </div>
            )
          })}
        </div>
      </main>

      <footer className="composer-bar">
        <div className="composer-inner">
          <textarea
            className="composer-input"
            rows={2}
            value={composerValue}
            placeholder="Message Harness... (Enter to send, Shift+Enter newline, Ctrl+Enter on empty to stream)"
            onChange={(e) => setComposerValue(e.target.value)}
            onKeyDown={handleComposerKeyDown}
          />
          <div className="composer-actions">
            <button
              type="button"
              className="btn btn--primary"
              onClick={startStream}
            >
              Stream
            </button>
            <button
              type="button"
              className="btn"
              onClick={toggleScrollTest}
            >
              {isScrollTesting ? 'Stop scroll' : 'Scroll test'}
            </button>
          </div>
        </div>
      </footer>
    </div>
  )
}
