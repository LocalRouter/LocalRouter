/**
 * Whether this page runs in a browser, served by the server it controls,
 * instead of in the desktop app. False in the website's demo, which imitates
 * the desktop app.
 */
export const isBrowserUi = (): boolean => document.documentElement.dataset.browserUi === 'true'

export function markBrowserUi() {
  document.documentElement.dataset.browserUi = 'true'
}

/** Set by `startBrowserUi`; forgets the token and shows the sign-in page. */
export const browserSession = { signOut: () => {} }
