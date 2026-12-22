/** Remembers the access token: for this tab, or on this browser if asked to. */
const KEY = 'localrouter-control-token'

export const tokenStore = {
  load: (): string | null => sessionStorage.getItem(KEY) ?? localStorage.getItem(KEY),
  save(token: string, remember: boolean) {
    this.clear()
    ;(remember ? localStorage : sessionStorage).setItem(KEY, token)
  },
  clear() {
    sessionStorage.removeItem(KEY)
    localStorage.removeItem(KEY)
  },
}
