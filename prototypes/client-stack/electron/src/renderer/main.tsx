import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { App } from './App'
import './styles.css'

const rootEl = document.getElementById('root')
if (rootEl) {
  const root = createRoot(rootEl)
  if (import.meta.env.PROD) {
    root.render(<App />)
  } else {
    root.render(
      <StrictMode>
        <App />
      </StrictMode>
    )
  }
}
