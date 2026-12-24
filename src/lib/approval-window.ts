import { createContext, useContext, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { getCurrentWebviewWindow, type WebviewWindow } from '@tauri-apps/api/webviewWindow'
import type { ShowApprovalPopupParams, ShowApprovalPopupResult } from '@/types/tauri-commands'

/** What an approval's view does with the window it is in. */
export type ApprovalWindow = Pick<
  WebviewWindow,
  'label' | 'listen' | 'setSize' | 'center' | 'close' | 'destroy' | 'isFocused' | 'onFocusChanged' | 'onCloseRequested'
> & {
  /** Opened hidden: shows it once its content is there. */
  present(): Promise<void>
}

/** The window of its own that an approval has on a computer and, as a frame, in a browser. */
function ownWindow(): ApprovalWindow {
  return Object.assign(getCurrentWebviewWindow(), {
    present: async () => {
      await invoke<ShowApprovalPopupResult>('show_approval_popup', {} satisfies ShowApprovalPopupParams)
    },
  })
}

/** Set where the approval is part of another page. */
export const ApprovalWindowContext = createContext<ApprovalWindow | null>(null)

export function useApprovalWindow(): ApprovalWindow {
  const given = useContext(ApprovalWindowContext)
  const [approvalWindow] = useState(() => given ?? ownWindow())
  return approvalWindow
}
