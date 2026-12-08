import { useState } from 'react'

export interface HudSnapshot {
  startupMs: number | null
  rssAllProcsMb: number | null
  frameAvgMs: number
  frameP95Ms: number
  frameMaxMs: number
  framesOver33Ms: number
  inputLastMs: number | null
  inputAvgMs: number | null
  inputP95Ms: number | null
  streamCharsPerSec: number
}

interface HudOverlayProps {
  visible: boolean
  snapshot: HudSnapshot
}

function fmt(val: number | null, digits = 1): string {
  if (val === null) return '—'
  return val.toFixed(digits)
}

export function HudOverlay({ visible, snapshot }: HudOverlayProps) {
  const [copied, setCopied] = useState(false)

  if (!visible) return null

  const handleCopy = () => {
    void navigator.clipboard.writeText(JSON.stringify(snapshot)).then(() => {
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1200)
    })
  }

  return (
    <aside className="hud" aria-label="Performance HUD">
      <div className="hud-header">
        <span>HUD (Electron + React)</span>
        <span className="hud-hint">F2 toggle</span>
      </div>

      <div className="hud-row">
        <span className="hud-label">startup ms</span>
        <span className="hud-val">
          {snapshot.startupMs === null ? '—' : `${snapshot.startupMs} ms`}
        </span>
      </div>

      <div className="hud-row">
        <span className="hud-label">RSS all procs</span>
        <span className="hud-val">
          {snapshot.rssAllProcsMb === null ? '—' : `${fmt(snapshot.rssAllProcsMb)} MB`}
        </span>
      </div>

      <div className="hud-row">
        <span className="hud-label">frame avg / p95</span>
        <span className="hud-val">
          {fmt(snapshot.frameAvgMs)} / {fmt(snapshot.frameP95Ms)} ms
        </span>
      </div>

      <div className="hud-row">
        <span className="hud-label">frame max / &gt;33ms</span>
        <span
          className={`hud-val ${snapshot.framesOver33Ms > 0 ? 'hud-val--warn' : ''}`}
        >
          {fmt(snapshot.frameMaxMs)} ms / {snapshot.framesOver33Ms}
        </span>
      </div>

      <div className="hud-row">
        <span className="hud-label">input last / avg / p95</span>
        <span className="hud-val">
          {fmt(snapshot.inputLastMs)} / {fmt(snapshot.inputAvgMs)} /{' '}
          {fmt(snapshot.inputP95Ms)} ms
        </span>
      </div>

      <div className="hud-row">
        <span className="hud-label">stream</span>
        <span className="hud-val">{Math.round(snapshot.streamCharsPerSec)} chars/s</span>
      </div>

      <div className="hud-footer">
        <span className="hud-hint">1s window · 50 keys</span>
        <button type="button" className="btn btn--small" onClick={handleCopy}>
          {copied ? 'Copied' : 'Copy results'}
        </button>
      </div>
    </aside>
  )
}
