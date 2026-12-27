import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import App from './App'
import { FirewallApproval } from './views/firewall-approval'
import { SamplingApproval } from './views/sampling-approval'
import { keepTypedText, markPhoneApp, phoneApp } from './lib/host'
import { openLinksOutside } from './lib/open-link'
import { ElicitationForm } from './views/elicitation-form'

/** Shows the view that belongs to this window. */
function RootView() {
  const label: string = (window as any).__TAURI_INTERNALS__?.metadata?.currentWebview?.label || ''
  if (label.startsWith('firewall-approval-')) return <FirewallApproval />
  if (label.startsWith('sampling-approval-')) return <SamplingApproval />
  if (label.startsWith('elicitation-form-')) return <ElicitationForm />
  return <App />
}

async function main() {
  keepTypedText()
  const root = createRoot(document.getElementById('root')!)
  if ('__TAURI_INTERNALS__' in window) {
    markPhoneApp()
    if (phoneApp()) openLinksOutside()
  } else {
    // A browser, not the app.
    const { startBrowserUi } = await import('./browser/start')
    await startBrowserUi(root)
  }
  root.render(
    <StrictMode>
      <RootView />
    </StrictMode>,
  )
}

void main()
