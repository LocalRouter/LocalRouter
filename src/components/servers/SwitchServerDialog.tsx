import { useEffect, useState } from "react"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { thisDevice } from "@/lib/host"
import { serverConnection, useServerConnection } from "@/hooks/useServerConnection"

/** Confirms leaving the built-in server, which stops its gateway. */
export function SwitchServerDialog() {
  const { confirming } = useServerConnection()
  // Keeps the name in place while the dialog closes.
  const [name, setName] = useState("")

  useEffect(() => {
    if (confirming) setName(confirming.name)
  }, [confirming])

  return (
    <AlertDialog open={confirming !== null} onOpenChange={(open) => !open && serverConnection.cancelSwitch()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Switch to {name}?</AlertDialogTitle>
          <AlertDialogDescription>
            This stops the server built into this app. Apps that use this {thisDevice()}’s gateway lose the LLM API and MCP
            until you switch back. Its settings are kept.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction onClick={() => void serverConnection.confirmSwitch()}>Switch</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
