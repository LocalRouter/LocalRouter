/**
 * The port of this machine a sign-in page sends the browser back to, or null
 * when it does not return here (device codes, hosted callbacks).
 */
export function signInReturnPort(authUrl: string): number | null {
  try {
    const redirect = new URL(authUrl).searchParams.get('redirect_uri')
    if (!redirect) return null
    const url = new URL(redirect)
    if (url.protocol !== 'http:' || !['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)) return null
    return Number(url.port || 80)
  } catch {
    return null
  }
}
