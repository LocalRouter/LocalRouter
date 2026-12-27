import { useRef, type PointerEvent } from "react"
import { KeyboardSensor, MouseSensor, TouchSensor, useSensor, useSensors } from "@dnd-kit/core"
import { sortableKeyboardCoordinates } from "@dnd-kit/sortable"

/** Further than this is no press. */
const PRESS_TOLERANCE = 8

/** Drag a row of a list with the mouse at once, and by touch after holding it:
 *  a swipe scrolls the list. */
export function useModelRowSensors() {
  return useSensors(
    useSensor(MouseSensor, { activationConstraint: { distance: PRESS_TOLERANCE } }),
    useSensor(TouchSensor, { activationConstraint: { delay: 250, tolerance: PRESS_TOLERANCE } }),
    useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
  )
}

/** Handlers for pressing a row that can also be dragged or scrolled. */
export function useModelRowPress(enabled: boolean, onPress: () => void) {
  const start = useRef<{ x: number; y: number } | null>(null)
  return {
    onPointerDown: (e: PointerEvent) => {
      start.current = { x: e.clientX, y: e.clientY }
    },
    onPointerUp: (e: PointerEvent) => {
      const from = start.current
      start.current = null
      if (!enabled || !from) return
      if (Math.abs(e.clientX - from.x) < PRESS_TOLERANCE && Math.abs(e.clientY - from.y) < PRESS_TOLERANCE) onPress()
    },
    // The browser scrolls instead.
    onPointerCancel: () => {
      start.current = null
    },
  }
}
