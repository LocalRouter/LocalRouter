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
import { serverConnection, useServerConnection } from "@/hooks/useServerConnection"
import type { ServiceDialog } from "@/lib/server-connection"

const TEXT: Record<ServiceDialog, { title: string; description: string; action: string }> = {
  install: {
    title: "Install the background service?",
    description:
      "The gateway then starts when you log in and keeps running after you quit this app. The service takes over from the built-in server, with the same address, settings and credentials. Requests in progress are interrupted.",
    action: "Install",
  },
  remove: {
    title: "Remove the background service?",
    description:
      "The built-in server takes over, with the same address, settings and credentials. The gateway then stops when you quit this app. Requests in progress are interrupted.",
    action: "Remove",
  },
}

/** Confirms moving this computer's server into the background service or back. */
export function BackgroundServiceDialog() {
  const { serviceDialog } = useServerConnection()
  // Keeps the text in place while the dialog closes.
  const [shown, setShown] = useState<ServiceDialog>("install")

  useEffect(() => {
    if (serviceDialog) setShown(serviceDialog)
  }, [serviceDialog])

  const text = TEXT[serviceDialog ?? shown]
  return (
    <AlertDialog open={serviceDialog !== null} onOpenChange={(open) => !open && serverConnection.closeServiceDialog()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{text.title}</AlertDialogTitle>
          <AlertDialogDescription>{text.description}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction onClick={() => void serverConnection.confirmServiceDialog()}>{text.action}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
