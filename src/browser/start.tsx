import type { Root } from "react-dom/client"
import { frameLabel } from "./approvals"
import { authorizeGateway, createBridge, installBridge } from "./bridge"
import { ControlClient, ControlError } from "./control-client"
import { browserSession, markBrowserUi } from "./environment"
import { SignInPage } from "./SignInPage"
import { tokenStore } from "./token-store"

/**
 * Prepares this page to run in a browser. Resolves once it is connected, after
 * asking for an access token if none is known.
 */
export async function startBrowserUi(root: Root): Promise<void> {
  markBrowserUi()
  const label = frameLabel()
  if (label && window.parent !== window && window.parent.__LOCALROUTER_BRIDGE__) {
    installBridge(window.parent.__LOCALROUTER_BRIDGE__, label)
    return
  }

  browserSession.signOut = () => {
    tokenStore.clear()
    location.reload()
  }
  const connect = async (token: string) => {
    const client = new ControlClient(token)
    const info = await client.info()
    window.fetch = authorizeGateway(token)
    window.__LOCALROUTER_BRIDGE__ = createBridge(client, info)
    installBridge(window.__LOCALROUTER_BRIDGE__, "main")
  }

  let notice: string | null = null
  const known = tokenStore.load()
  if (known) {
    try {
      return await connect(known)
    } catch (error) {
      notice = error instanceof Error ? error.message : String(error)
      if (error instanceof ControlError && error.kind === "unauthorized") tokenStore.clear()
    }
  }
  await new Promise<void>((resolve) => {
    root.render(
      <SignInPage
        notice={notice}
        onSubmit={async (token, remember) => {
          await connect(token)
          tokenStore.save(token, remember)
          resolve()
        }}
      />,
    )
  })
}
