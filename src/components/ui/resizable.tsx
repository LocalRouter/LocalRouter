import * as React from "react"
import { ArrowLeft, GripVertical } from "lucide-react"
import {
  Panel,
  Group,
  Separator,
} from "react-resizable-panels"

import { cn } from "@/lib/utils"
import { useBack } from "@/hooks/use-back"
import { useNarrow } from "@/hooks/use-narrow"

// Map legacy 'direction' prop to new 'orientation' prop
type ResizablePanelGroupProps = Omit<React.ComponentProps<typeof Group>, 'orientation'> & {
  direction?: "horizontal" | "vertical"
  /**
   * For a list with the detail of its selected item: whether one is selected.
   * On a narrow screen the group then shows either the list or the detail.
   */
  detailOpen?: boolean
  /** Goes back to the list. */
  onCloseDetail?: () => void
}

const ResizablePanelGroup = ({ detailOpen, onCloseDetail, ...props }: ResizablePanelGroupProps) => {
  const narrow = useNarrow()
  if (narrow && onCloseDetail) {
    return <OnePanel className={props.className} detailOpen={detailOpen ?? false} onCloseDetail={onCloseDetail}>{props.children}</OnePanel>
  }
  if (narrow && props.direction === "horizontal") {
    return (
      <div className={cn("flex w-full flex-col divide-y", props.className)}>
        {panelContents(props.children).map((content, index) => <div key={index} className="min-w-0">{content}</div>)}
      </div>
    )
  }
  return <PanelGroup {...props} />
}

const PanelGroup = ({ className, direction, ...props }: ResizablePanelGroupProps) => (
  <Group
    orientation={direction}
    className={cn(
      "flex h-full w-full",
      direction === "vertical" && "flex-col",
      className
    )}
    {...props}
  />
)

/** What the panels among `children` contain. */
function panelContents(children: React.ReactNode): React.ReactNode[] {
  return React.Children.toArray(children).flatMap((child) => {
    if (!React.isValidElement<{ children?: React.ReactNode }>(child)) return []
    if (child.type === React.Fragment) return panelContents(child.props.children)
    return child.type === Panel ? [child.props.children] : []
  })
}

function OnePanel({
  className,
  children,
  detailOpen,
  onCloseDetail,
}: Required<Pick<ResizablePanelGroupProps, "detailOpen" | "onCloseDetail">> & {
  className?: string
  children: React.ReactNode
}) {
  useBack(detailOpen, onCloseDetail)
  const [list, detail] = panelContents(children)
  return (
    <div className={cn("flex h-full w-full flex-col overflow-hidden", className)}>
      {/* Stays, so it is where the user left it. */}
      <div className={cn("min-h-0 flex-1", detailOpen && "hidden")}>{list}</div>
      {detailOpen && (
        <>
          <button
            onClick={onCloseDetail}
            className="flex h-10 shrink-0 items-center gap-2 border-b px-3 text-sm text-muted-foreground hover:text-foreground"
          >
            <ArrowLeft className="h-4 w-4" />
            Back
          </button>
          <div className="min-h-0 flex-1 overflow-hidden">{detail}</div>
        </>
      )}
    </div>
  )
}

const ResizablePanel = Panel

const ResizableHandle = ({
  withHandle,
  orientation = "horizontal",
  className,
  ...props
}: React.ComponentProps<typeof Separator> & {
  withHandle?: boolean
  orientation?: "horizontal" | "vertical"
}) => (
  <Separator
    className={cn(
      // Base
      "relative flex items-center justify-center bg-border",
      "focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring focus-visible:ring-offset-1",
      orientation === "horizontal"
        ? [
            // Horizontal split (vertical divider bar)
            "w-px cursor-col-resize",
            "after:absolute after:inset-y-0 after:left-1/2 after:w-3 after:-translate-x-1/2",
          ]
        : [
            // Vertical split (horizontal divider bar)
            "h-px w-full cursor-row-resize",
            "after:absolute after:inset-x-0 after:top-1/2 after:h-3 after:-translate-y-1/2",
          ],
      className
    )}
    {...props}
  >
    {withHandle && (
      <div className={cn(
        "z-10 flex items-center justify-center rounded-sm border bg-border",
        orientation === "horizontal" ? "h-4 w-3" : "h-3 w-4 rotate-90"
      )}>
        <GripVertical className="h-2.5 w-2.5" />
      </div>
    )}
  </Separator>
)

export { ResizablePanelGroup, ResizablePanel, ResizableHandle }
