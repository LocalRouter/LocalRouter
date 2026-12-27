import { invoke } from '@tauri-apps/api/core'
import type { OpenLinkParams } from '@/types/tauri-commands'

/**
 * Opens a web or mail address in the user's browser or mail program. The
 * shell plugin's own `open` starts a desktop program, which a phone has not.
 */
export async function openLink(url: string): Promise<void> {
  await invoke('open_link', { url } satisfies OpenLinkParams)
}

/** The address of a link that is meant for a new window, not for this page. */
export function outsideLink(target: EventTarget | null): string | null {
  const link = target instanceof Element ? target.closest<HTMLAnchorElement>('a[target="_blank"]') : null
  return link && /^(https?:|mailto:)/.test(link.href) ? link.href : null
}

/** Has links that open a new window go to the browser. A phone's web view has no other window. */
export function openLinksOutside() {
  document.addEventListener(
    'click',
    (event) => {
      const url = outsideLink(event.target)
      if (!url) return
      event.preventDefault()
      openLink(url).catch((e) => console.error('Failed to open a link:', e))
    },
    true,
  )
}
