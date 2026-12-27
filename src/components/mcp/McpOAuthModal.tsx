import React, { useState, useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-shell';
import { CheckCircle2, Loader2 } from 'lucide-react';
import { SignInReturn } from '@/components/servers/SignInReturn';
import { Button } from '@/components/ui/Button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { pollUntil } from '@/utils/poll';
import type { OAuthBrowserFlowResult, OAuthBrowserFlowStatus, StartMcpOAuthBrowserFlowParams, PollMcpOAuthBrowserStatusParams, CancelMcpOAuthBrowserFlowParams } from '@/types/tauri-commands';

interface McpOAuthModalProps {
  isOpen: boolean;
  onClose: () => void;
  serverId: string;
  serverName: string;
  onSuccess: () => void;
}

export const McpOAuthModal: React.FC<McpOAuthModalProps> = ({
  isOpen,
  onClose,
  serverId,
  serverName,
  onSuccess,
}) => {
  const flowGeneration = useRef(0);
  const successTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const stopPolling = useRef<(() => void) | null>(null);
  // Started on the server and not known to be over
  const flowRunning = useRef(false);
  const [flowResult, setFlowResult] = useState<OAuthBrowserFlowResult | null>(null);
  const [flowStatus, setFlowStatus] = useState<OAuthBrowserFlowStatus | null>(null);

  // The server knows a sign-in only by its MCP server, so starting and
  // cancelling go one after the other: no cancel hits a later sign-in.
  const calls = useRef<Promise<unknown>>(Promise.resolve());
  const inOrder = <T,>(call: () => Promise<T>): Promise<T> => {
    const result = calls.current.then(call);
    calls.current = result.catch(() => {});
    return result;
  };
  const cancelOnServer = () =>
    invoke('cancel_mcp_oauth_browser_flow', { serverId } satisfies CancelMcpOAuthBrowserFlowParams).catch(() => {});

  const cancelFlow = () => {
    flowGeneration.current += 1;
    if (successTimer.current) clearTimeout(successTimer.current);
    stopPolling.current?.();
    if (!flowRunning.current) return;
    flowRunning.current = false;
    void inOrder(cancelOnServer);
  };

  useEffect(() => cancelFlow, [serverId]);

  // Start OAuth flow when modal opens
  useEffect(() => {
    if (isOpen && !flowResult) {
      void startOAuthFlow();
    }
  }, [isOpen]);

  const startOAuthFlow = async () => {
    cancelFlow();
    const generation = flowGeneration.current;
    setFlowResult(null);
    setFlowStatus(null);
    try {
      const result = await inOrder(async () => {
        if (generation !== flowGeneration.current) return null;
        const started = await invoke<OAuthBrowserFlowResult>('start_mcp_oauth_browser_flow', {
          serverId,
        } satisfies StartMcpOAuthBrowserFlowParams);
        if (generation === flowGeneration.current) return started;
        await cancelOnServer();
        return null;
      });
      if (!result) return;
      flowRunning.current = true;
      setFlowResult(result);
      setFlowStatus({ type: 'Pending' });
      waitForSignIn();
      openUrl(result.auth_url);
    } catch (err) {
      if (generation !== flowGeneration.current) return;
      console.error('Failed to start OAuth flow:', err);
      setFlowStatus({ type: 'Error', message: String(err) });
    }
  };

  const waitForSignIn = () => {
    stopPolling.current = pollUntil<OAuthBrowserFlowStatus>({
      every: 2000,
      ask: async () => {
        const status = await invoke<OAuthBrowserFlowStatus>('poll_mcp_oauth_browser_status', {
          serverId,
        } satisfies PollMcpOAuthBrowserStatusParams);
        return status.type === 'Pending' ? null : status;
      },
      onAnswer: (status) => {
        setFlowStatus(status);
        if (status.type !== 'Success') return;
        flowRunning.current = false;
        successTimer.current = setTimeout(() => close(true), 1500);
      },
      onGiveUp: (err) => {
        console.error('Failed to poll OAuth status:', err);
        setFlowStatus({ type: 'Error', message: String(err) });
      },
    });
  };

  const close = (signedIn: boolean) => {
    cancelFlow();
    setFlowResult(null);
    setFlowStatus(null);
    if (signedIn) onSuccess();
    onClose();
  };

  // The URL is also shown, so it can be opened by hand.
  const openUrl = (url: string) => {
    open(url).catch((err) => console.error('Failed to open browser:', err));
  };

  const failure = flowStatus?.type === 'Error' ? flowStatus.message
    : flowStatus?.type === 'Timeout' ? 'Authentication timeout (5 minutes). Please try again.'
    : null;

  return (
    <Dialog open={isOpen} onOpenChange={(isOpen) => { if (!isOpen) close(flowStatus?.type === 'Success'); }}>
      {/* The user moves between this window and the browser: a click beside it does not cancel. */}
      <DialogContent className="max-w-md" onInteractOutside={(event) => event.preventDefault()}>
        <DialogHeader>
          <DialogTitle>Authenticate with {serverName}</DialogTitle>
          <DialogDescription>Sign in to this MCP server in your browser, then return here.</DialogDescription>
        </DialogHeader>

        {failure && (
          <div className="space-y-3">
            <div role="alert" className="rounded border border-destructive/40 bg-destructive/10 px-4 py-3 text-sm text-destructive">
              <p className="mb-1 font-semibold">Error</p>
              <p className="break-words">{failure}</p>
            </div>
            <Button className="w-full" onClick={() => void startOAuthFlow()}>Try again</Button>
          </div>
        )}

        {flowStatus?.type === 'Pending' && flowResult && (
          <div className="min-w-0 space-y-4">
            <div className="rounded border border-blue-500/40 bg-blue-500/10 p-4">
              <p className="mb-2 text-sm text-blue-700 dark:text-blue-300">
                A browser window should have opened automatically. If not, click the button below:
              </p>
              <Button className="w-full" onClick={() => openUrl(flowResult.auth_url)}>Open Browser</Button>
            </div>

            <div className="rounded border bg-muted/50 p-3 text-xs">
              <div className="mb-1 text-muted-foreground">Authorization URL:</div>
              <div className="flex items-center gap-2">
                <code className="flex-1 break-all font-mono">{flowResult.auth_url.substring(0, 60)}...</code>
                <Button variant="secondary" size="sm" title="Copy URL" onClick={() => void navigator.clipboard.writeText(flowResult.auth_url)}>
                  Copy
                </Button>
              </div>
              <div className="mt-2 break-all text-muted-foreground">Redirect URI: {flowResult.redirect_uri}</div>
            </div>

            <SignInReturn authUrl={flowResult.auth_url} />

            <div role="status" className="flex items-center justify-center gap-2 text-sm text-muted-foreground">
              <Loader2 className="h-5 w-5 animate-spin" />
              <span>Waiting for authorization...</span>
            </div>
          </div>
        )}

        {flowStatus?.type === 'Success' && (
          <div role="status" className="space-y-3 text-center">
            <CheckCircle2 className="mx-auto h-12 w-12 text-green-500" />
            <p className="text-lg font-semibold">Authentication Successful!</p>
            <p className="text-sm text-muted-foreground">Your {serverName} MCP server has been authenticated.</p>
            {flowStatus.expires_in && (
              <p className="text-xs text-muted-foreground">
                Token expires in {Math.floor(flowStatus.expires_in / 3600)} hours
              </p>
            )}
          </div>
        )}

        {!flowStatus && (
          <div role="status" aria-label="Starting the sign-in" className="flex items-center justify-center py-8">
            <Loader2 className="h-8 w-8 animate-spin text-muted-foreground" />
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
};
