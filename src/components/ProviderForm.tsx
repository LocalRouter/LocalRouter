import { GatewayRoutingSettings, GATEWAY_CONFIG_KEY } from '@/components/providers/GatewayRoutingSettings'
import { useState, useEffect, useCallback } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { openLink } from '@/lib/open-link'
import { SignInReturn } from '@/components/servers/SignInReturn'
import { isValidHttpUrl } from '@/utils/url'
import Button from './ui/Button'
import Input from './ui/Input'
import { Textarea } from './ui/textarea'
import { EyeIcon, EyeSlashIcon } from '@heroicons/react/24/outline'
import type { OAuthCredentialView } from '@/types/tauri-commands'
import { errorMessage } from '@/utils/errors'
import { OAUTH_PROVIDER_MAP } from '@/components/OAuthSettingsControls'

export interface SetupParameter {
  key: string
  param_type: string
  required: boolean
  description: string
  default_value?: string
  sensitive: boolean
}

export type ProviderCategory = 'embedded' | 'generic' | 'local' | 'subscription' | 'first_party' | 'third_party'

export interface ProviderType {
  provider_type: string
  display_name: string
  category: ProviderCategory
  description: string
  setup_parameters: SetupParameter[]
  /** Rust: ProviderTypeInfo.default_free_tier */
  default_free_tier?: { kind: string }
  free_tier_short_text?: string
  free_tier_long_text?: string
  docs_url?: string | null
  api_key_url?: string | null
  /** False for retired types that are hidden from the Add Provider list */
  listed?: boolean
}

interface OAuthFlowResult {
  type: 'pending' | 'success' | 'error'
  user_code?: string
  verification_url?: string
  instructions?: string
  message?: string
}

interface ProviderFormProps {
  mode: 'create' | 'edit'
  providerType: ProviderType
  initialInstanceName?: string
  initialConfig?: Record<string, string>
  onSubmit: (providerType: string, instanceName: string, config: Record<string, string>) => Promise<void>
  onCancel: () => void
  isSubmitting?: boolean
}

/**
 * Unified provider form component for creating and editing provider instances.
 * Dynamically renders form fields based on the provider type's setup parameters.
 */
/**
 * Inline controls shown for an already-authenticated OAuth provider.
 * Lets the user peek at / copy the stored access token and trigger a
 * fresh OAuth flow if the saved credential needs replacing (e.g. the
 * token was revoked upstream).
 */
function OAuthCredentialControls({
  providerId,
  onReconnect,
}: {
  providerId: string
  onReconnect: () => void
}) {
  const [cred, setCred] = useState<OAuthCredentialView | null>(null)
  const [showToken, setShowToken] = useState(false)

  useEffect(() => {
    invoke<OAuthCredentialView | null>('get_oauth_token', { providerId })
      .then((c) => setCred(c))
      .catch((e) => console.error('Failed to load OAuth credential:', e))
  }, [providerId])

  const tokenPreview = cred?.access_token
    ? showToken
      ? cred.access_token
      : `${cred.access_token.slice(0, 12)}…${cred.access_token.slice(-4)}`
    : null

  const expiresLabel =
    cred?.expires_at != null
      ? new Date(cred.expires_at * 1000).toLocaleString()
      : null

  return (
    <div className="p-3 bg-background rounded border space-y-2 text-xs">
      {cred ? (
        <>
          <div className="flex items-center justify-between gap-2">
            <span className="text-muted-foreground">Access token</span>
            <div className="flex gap-1">
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => setShowToken((v) => !v)}
                title={showToken ? 'Hide token' : 'Show token'}
              >
                {showToken ? <EyeSlashIcon className="h-3 w-3" /> : <EyeIcon className="h-3 w-3" />}
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => {
                  if (cred.access_token) {
                    navigator.clipboard.writeText(cred.access_token)
                  }
                }}
                title="Copy token"
              >
                Copy
              </Button>
            </div>
          </div>
          <p className="font-mono break-all text-muted-foreground">{tokenPreview}</p>
          {expiresLabel && (
            <p className="text-muted-foreground">Expires: {expiresLabel}</p>
          )}
          {cred.account_id && (
            <p className="text-muted-foreground">Account: {cred.account_id}</p>
          )}
        </>
      ) : (
        <p className="text-muted-foreground">No token details available.</p>
      )}
      <Button type="button" size="sm" variant="secondary" onClick={onReconnect}>
        Reconnect
      </Button>
    </div>
  )
}

export default function ProviderForm({
  mode,
  providerType,
  initialInstanceName = '',
  initialConfig = {},
  onSubmit,
  onCancel,
  isSubmitting = false,
}: ProviderFormProps) {
  const [instanceName, setInstanceName] = useState(initialInstanceName)
  const [config, setConfig] = useState<Record<string, string>>(initialConfig)
  const [visibleFields, setVisibleFields] = useState<Set<string>>(new Set())

  // OAuth state
  const [oauthStatus, setOauthStatus] = useState<'idle' | 'pending' | 'success' | 'error'>('idle')
  const [oauthResult, setOauthResult] = useState<OAuthFlowResult | null>(null)
  const [oauthError, setOauthError] = useState<string | null>(null)

  // Check if this provider requires OAuth
  const hasOAuthParam = providerType.setup_parameters.some(p => p.param_type === 'oauth')
  const oauthProviderId = OAUTH_PROVIDER_MAP[providerType.provider_type]

  // Generate default instance name for create mode (fallback if none provided)
  useEffect(() => {
    if (mode === 'create' && !initialInstanceName) {
      setInstanceName(providerType.display_name)
    }
  }, [mode, providerType.display_name, initialInstanceName])

  // Check if OAuth is already authenticated
  useEffect(() => {
    if (hasOAuthParam && oauthProviderId) {
      invoke<string[]>('list_oauth_credentials')
        .then((providers) => {
          if (providers.includes(oauthProviderId)) {
            setOauthStatus('success')
            setConfig(prev => ({ ...prev, oauth: 'authenticated' }))
          }
        })
        .catch(console.error)
    }
  }, [hasOAuthParam, oauthProviderId])

  // Poll OAuth status when pending
  useEffect(() => {
    if (oauthStatus !== 'pending' || !oauthProviderId) return

    let consecutiveErrors = 0
    const pollInterval = setInterval(async () => {
      try {
        const result = await invoke<OAuthFlowResult>('poll_oauth_status', { providerId: oauthProviderId })
        consecutiveErrors = 0
        if (result.type === 'success') {
          setOauthStatus('success')
          setOauthResult(null)
          setConfig(prev => ({ ...prev, oauth: 'authenticated' }))
          clearInterval(pollInterval)
        } else if (result.type === 'error') {
          setOauthStatus('error')
          setOauthError(result.message || 'OAuth failed')
          clearInterval(pollInterval)
        }
      } catch (err) {
        consecutiveErrors++
        console.error('OAuth poll error:', err)
        if (consecutiveErrors >= 3) {
          setOauthStatus('error')
          setOauthError(errorMessage(err, 'OAuth poll failed'))
          clearInterval(pollInterval)
        }
      }
    }, 2000)

    return () => clearInterval(pollInterval)
  }, [oauthStatus, oauthProviderId])

  const startOAuthFlow = useCallback(async () => {
    if (!oauthProviderId) return

    setOauthStatus('pending')
    setOauthError(null)

    try {
      const result = await invoke<OAuthFlowResult>('start_oauth_flow', { providerId: oauthProviderId })
      setOauthResult(result)

      if (result.type === 'success') {
        setOauthStatus('success')
        setConfig(prev => ({ ...prev, oauth: 'authenticated' }))
      } else if (result.type === 'error') {
        setOauthStatus('error')
        setOauthError(result.message || 'OAuth failed')
      } else if (result.type === 'pending' && result.verification_url) {
        // Automatically open the browser for OAuth (for PKCE flows)
        // Device code flows (like GitHub Copilot) show a code instead
        if (!result.user_code && isValidHttpUrl(result.verification_url)) {
          try {
            await openLink(result.verification_url)
          } catch (e) {
            console.error('Failed to open browser:', e)
          }
        }
      }
    } catch (err) {
      // Tauri `invoke` rejects with a raw string for commands that
      // return `Result<T, String>` — that's NOT an Error instance, so
      // plain `err.message` discarded the real backend message and the
      // user only ever saw a generic fallback (e.g. when port 1455 was
      // already bound by Codex, the user couldn't tell).
      console.error('start_oauth_flow failed:', err)
      setOauthStatus('error')
      setOauthError(errorMessage(err, 'Failed to start OAuth flow'))
    }
  }, [oauthProviderId])

  // Update config when initialConfig changes (edit mode)
  useEffect(() => {
    if (mode === 'edit' && initialConfig) {
      setConfig(initialConfig)
    }
  }, [mode, initialConfig])

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()

    if (!instanceName.trim()) {
      alert('Instance name is required')
      return
    }

    // Validate required parameters (skip OAuth params - they're handled separately)
    for (const param of providerType.setup_parameters) {
      if (param.param_type === 'oauth') {
        // OAuth validation: must be authenticated
        if (oauthStatus !== 'success') {
          alert('Please complete authentication first')
          return
        }
        continue
      }
      if (param.required && !config[param.key]?.trim()) {
        alert(`${param.description} is required`)
        return
      }
    }

    await onSubmit(providerType.provider_type, instanceName, config)
  }

  // Check if form can be submitted
  const canSubmit = !isSubmitting && (
    !hasOAuthParam || oauthStatus === 'success'
  )

  // Local Embedded providers are added by name only; their engine settings
  // (all optional) are edited afterwards in the provider's Settings tab.
  const visibleParameters =
    mode === 'create' && providerType.category === 'embedded'
      ? providerType.setup_parameters.filter((p) => p.required)
      : providerType.setup_parameters

  const handleConfigChange = (key: string, value: string) => {
    setConfig((prev) => ({ ...prev, [key]: value }))
  }

  const toggleFieldVisibility = (key: string) => {
    setVisibleFields((prev) => {
      const newSet = new Set(prev)
      if (newSet.has(key)) {
        newSet.delete(key)
      } else {
        newSet.add(key)
      }
      return newSet
    })
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-4">
      {/* Instance Name Field */}
      <Input
        label="Instance Name *"
        placeholder="e.g., OpenAI, Groq"
        value={instanceName}
        onChange={(e) => setInstanceName(e.target.value)}
        required
        helperText="Unique name to identify this provider instance"
      />

      {/* Dynamic Parameter Fields */}
      {visibleParameters.map((param) => {
        if (param.key === GATEWAY_CONFIG_KEY) return <GatewayRoutingSettings key={param.key} providerType={providerType.provider_type} value={config[param.key] || ''} onChange={value => setConfig(prev => ({ ...prev, [param.key]: value }))} />
        // Handle OAuth parameters
        if (param.param_type === 'oauth') {
          return (
            <div key={param.key} className="space-y-3 p-4 border rounded-lg bg-muted/30">
              <div className="flex items-center justify-between">
                <div>
                  <p className="font-medium text-sm">Authentication</p>
                  <p className="text-xs text-muted-foreground">{param.description}</p>
                </div>
                {oauthStatus === 'success' && (
                  <span className="text-xs text-green-600 dark:text-green-400 font-medium">
                    ✓ Connected
                  </span>
                )}
              </div>

              {oauthStatus === 'idle' && (
                <Button type="button" onClick={startOAuthFlow} variant="secondary">
                  Connect with {providerType.display_name}
                </Button>
              )}

              {oauthStatus === 'pending' && (
                <div className="space-y-2 text-sm">
                  {/* Device code flow (GitHub Copilot) - shows code to enter */}
                  {oauthResult?.user_code && (
                    <>
                      <div className="p-3 bg-background rounded border">
                        <p className="text-muted-foreground mb-1">Enter this code:</p>
                        <p className="font-mono text-lg font-bold">{oauthResult.user_code}</p>
                      </div>
                      {oauthResult.verification_url && (
                        <p className="text-muted-foreground">
                          Visit:{' '}
                          {isValidHttpUrl(oauthResult.verification_url) ? (
                            <a
                              href={oauthResult.verification_url}
                              target="_blank"
                              rel="noopener noreferrer"
                              className="text-blue-500 hover:underline"
                            >
                              {oauthResult.verification_url}
                            </a>
                          ) : (
                            <span>{oauthResult.verification_url}</span>
                          )}
                        </p>
                      )}
                    </>
                  )}
                  {/* Browser PKCE flow - browser opened automatically; also
                      surface the URL so the user can reopen/copy it if the
                      auto-open failed (common on headless/remote setups). */}
                  {!oauthResult?.user_code && (
                    <div className="p-3 bg-background rounded border space-y-2">
                      <p className="text-muted-foreground text-center">
                        A browser window has been opened. If it didn't, use the link below.
                      </p>
                      {oauthResult?.verification_url && isValidHttpUrl(oauthResult.verification_url) && (
                        <div className="flex flex-col gap-2">
                          <a
                            href={oauthResult.verification_url}
                            target="_blank"
                            rel="noopener noreferrer"
                            className="text-blue-500 hover:underline text-xs break-all"
                            title="Open in browser"
                          >
                            {oauthResult.verification_url}
                          </a>
                          <div className="flex gap-2">
                            <Button
                              type="button"
                              size="sm"
                              variant="secondary"
                              onClick={() => oauthResult.verification_url && openLink(oauthResult.verification_url)}
                            >
                              Open in Browser
                            </Button>
                            <Button
                              type="button"
                              size="sm"
                              variant="secondary"
                              onClick={() => {
                                if (oauthResult.verification_url) {
                                  navigator.clipboard.writeText(oauthResult.verification_url)
                                }
                              }}
                            >
                              Copy Link
                            </Button>
                          </div>
                          <SignInReturn authUrl={oauthResult.verification_url} />
                        </div>
                      )}
                    </div>
                  )}
                  <p className="text-muted-foreground animate-pulse text-center">
                    Waiting for authentication...
                  </p>
                </div>
              )}

              {oauthStatus === 'error' && (
                <div className="space-y-2">
                  <p className="text-sm text-red-500">{oauthError}</p>
                  <Button type="button" onClick={startOAuthFlow} variant="secondary" size="sm">
                    Try Again
                  </Button>
                </div>
              )}

              {oauthStatus === 'success' && (
                <div className="space-y-3">
                  <p className="text-sm text-green-600 dark:text-green-400">
                    Successfully authenticated.
                  </p>

                  {/* Token view + reconnect — only meaningful once we have
                      a stored credential. `showToken` toggles between a
                      masked preview and the raw access token. */}
                  {oauthProviderId && (
                    <OAuthCredentialControls providerId={oauthProviderId} onReconnect={startOAuthFlow} />
                  )}
                </div>
              )}
            </div>
          )
        }

        const isFieldVisible = visibleFields.has(param.key)
        const isSensitive = param.sensitive
        const fieldType = isSensitive && !isFieldVisible
          ? 'password'
          : param.param_type === 'number'
          ? 'number'
          : param.param_type === 'boolean'
          ? 'checkbox'
          : 'text'

        const label = `${param.description}${param.required ? ' *' : ' (Optional)'}`

        // Multi-line HTTP header list ("Name: Value" per line)
        if (param.param_type === 'headers') {
          return (
            <div key={param.key} className="space-y-2">
              <label className="text-sm font-medium leading-none">{label}</label>
              <Textarea
                placeholder={'X-Api-Version: 2024-01-01\nX-Tenant-Id: acme'}
                value={config[param.key] || ''}
                onChange={(e) => handleConfigChange(param.key, e.target.value)}
                rows={3}
                className="font-mono text-xs"
              />
              <p className="text-xs text-muted-foreground">
                One header per line, in "Name: Value" format
              </p>
            </div>
          )
        }

        // Handle boolean/checkbox parameters differently
        if (param.param_type === 'boolean') {
          return (
            <div key={param.key} className="flex items-center gap-2">
              <input
                type="checkbox"
                id={param.key}
                checked={(config[param.key] ?? param.default_value) === 'true'}
                onChange={(e) => handleConfigChange(param.key, e.target.checked.toString())}
                className="w-4 h-4 text-blue-600 rounded focus:ring-blue-500"
              />
              <label htmlFor={param.key} className="text-sm font-medium text-gray-700 dark:text-gray-300">
                {param.description}
              </label>
            </div>
          )
        }

        // Point at the provider's key page from the field that needs it —
        // the moment the user is actually stuck.
        const keyUrl = providerType.api_key_url
        const showKeyHelp =
          param.param_type === 'api_key' && !!keyUrl && isValidHttpUrl(keyUrl)

        // Render text/password/number fields with optional visibility toggle
        return (
          <div key={param.key} className="relative">
            <Input
              label={label}
              type={fieldType}
              placeholder={param.default_value || ''}
              value={config[param.key] || ''}
              onChange={(e) => handleConfigChange(param.key, e.target.value)}
              required={param.required}
            />
            {isSensitive && (
              <button
                type="button"
                onClick={() => toggleFieldVisibility(param.key)}
                className="absolute right-3 top-9 text-gray-500 dark:text-gray-400 hover:text-gray-700 dark:hover:text-gray-300 focus:outline-none"
                title={isFieldVisible ? 'Hide' : 'Show'}
              >
                {isFieldVisible ? (
                  <EyeSlashIcon className="h-5 w-5" />
                ) : (
                  <EyeIcon className="h-5 w-5" />
                )}
              </button>
            )}
            {showKeyHelp && (
              <button
                type="button"
                onClick={() => openLink(keyUrl!)}
                className="mt-1.5 text-xs text-blue-600 dark:text-blue-400 hover:underline focus:outline-none"
              >
                Where do I find my {providerType.display_name} API key?
              </button>
            )}
          </div>
        )
      })}

      {/* Form Actions */}
      <div className="flex gap-2 mt-6">
        <Button type="submit" disabled={!canSubmit}>
          {isSubmitting ? 'Saving...' : mode === 'create' ? 'Add Provider' : 'Save Changes'}
        </Button>
        <Button type="button" variant="secondary" onClick={onCancel} disabled={isSubmitting}>
          Cancel
        </Button>
      </div>
    </form>
  )
}
