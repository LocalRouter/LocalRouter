/**
 * The usage-reset mark the menu bar draws inside a usage bar: a circular
 * arrow (a ring open at the upper right, with an arrowhead at the gap's right
 * end), with a dot in its middle when LocalRouter uses resets automatically
 * at the limit. Same shapes as `reset_mark_shape` in
 * crates/lr-core/src/control/tray_graph.rs, in its 12 × 11 box.
 */
export function ResetMarkIcon({ armed = false, className }: { armed?: boolean; className?: string }) {
  return (
    <svg viewBox="0 0 12 11" className={className} fill="currentColor" aria-hidden>
      {/* Ring of radius 3.3–4.9 around (5.5, 5.5), open from -80° to -10°. */}
      <path d="M9.538 4.788A4.1 4.1 0 1 1 6.212 1.462" fill="none" stroke="currentColor" strokeWidth={1.6} />
      <path d="M7 3h5l-2.5 3z" />
      {armed && <circle cx={5.5} cy={5.5} r={1.7} />}
    </svg>
  )
}
