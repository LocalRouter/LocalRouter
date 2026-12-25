/**
 * What each type of approval is called and which main actions it offers. The
 * approval dialogs show them, and so do the notifications of the Android app,
 * which read the same file (src-tauri/src/watch/cards.rs).
 */
import types from './approval-types.json'

export const APPROVAL_TYPES = types
export type ApprovalType = keyof typeof types
