/**
 * Where this page and the server it controls run. A phone runs the same
 * interface as a computer, but has no tray, updates of its own or login, and
 * its server cannot start other programs.
 */

import { isBrowserUi } from '../browser/environment'

export type PhoneSystem = 'android' | 'ios'

export const isPhoneSystem = (os: string | null | undefined): os is PhoneSystem => os === 'android' || os === 'ios'

/** Reads the system from what a web view says about itself. An iPad claims to be a Mac. */
export function phoneSystem(userAgent: string, touchPoints: number): PhoneSystem | null {
  if (/Android/.test(userAgent)) return 'android'
  if (/iPhone|iPad|iPod/.test(userAgent) || (/Macintosh/.test(userAgent) && touchPoints > 1)) return 'ios'
  return null
}

/** Remembers that this page is the phone app, if it is. Not for a browser on a phone. */
export function markPhoneApp() {
  const system = phoneSystem(navigator.userAgent, navigator.maxTouchPoints)
  if (system) document.documentElement.dataset.phoneApp = system
}

/**
 * Keeps on-screen keyboards from changing addresses, keys and names: "http" to
 * "Http", straight quotes to curly ones. Prose keeps their help.
 */
export function keepTypedText() {
  document.addEventListener(
    'focusin',
    ({ target }) => {
      if (!(target instanceof HTMLElement) || !target.matches('input, textarea.font-mono')) return
      if (target.hasAttribute('autocapitalize')) return
      target.setAttribute('autocapitalize', 'none')
      target.setAttribute('autocorrect', 'off')
      target.setAttribute('spellcheck', 'false')
    },
    true,
  )
}

export function phoneApp(): PhoneSystem | null {
  if (typeof document === 'undefined') return null
  const system = document.documentElement.dataset.phoneApp
  return isPhoneSystem(system) ? system : null
}

/** The app on a computer, which has a tray, updates itself and starts at login. */
export const isDesktopApp = (): boolean => !isBrowserUi() && phoneApp() === null

/** What the user calls the device this page is on. */
export const thisDevice = (): 'phone' | 'computer' => (phoneApp() ? 'phone' : 'computer')
