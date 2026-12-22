import * as React from "react"
import { AlertTriangle } from "lucide-react"
import { Button } from "@/components/ui/Button"

/**
 * Keeps a view that fails to render from taking down the whole window, which
 * would also hide the connection banner and the server switcher.
 */
export class ViewErrorBoundary extends React.Component<{ children: React.ReactNode }, { error: Error | null }> {
  state: { error: Error | null } = { error: null }

  static getDerivedStateFromError(error: unknown) {
    return { error: error instanceof Error ? error : new Error(String(error)) }
  }

  componentDidCatch(error: unknown, info: React.ErrorInfo) {
    console.error("View failed to render:", error, info.componentStack)
  }

  render() {
    const { error } = this.state
    if (!error) return this.props.children
    return (
      <div role="alert" className="mx-auto mt-12 max-w-md space-y-3 text-center">
        <AlertTriangle className="mx-auto h-6 w-6 text-destructive" />
        <p className="text-sm font-medium">This page could not be shown</p>
        <p className="break-words text-xs text-muted-foreground">{error.message}</p>
        <Button variant="outline" onClick={() => this.setState({ error: null })}>
          Try again
        </Button>
      </div>
    )
  }
}
