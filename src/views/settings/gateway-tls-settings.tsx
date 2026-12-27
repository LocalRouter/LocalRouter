import { useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { pickPath } from "@/lib/pick-path"
import { MachineName } from "@/components/servers/ServerHostNotice"
import { Button } from "@/components/ui/Button"
import { Checkbox } from "@/components/ui/checkbox"
import { Input } from "@/components/ui/Input"
import { Label } from "@/components/ui/label"
import type { GatewayTlsConfig, GenerateGatewayTlsCertificateParams } from "@/types/tauri-commands"

const EXPIRY_NOTICE_MS = 30 * 24 * 60 * 60 * 1000

interface GatewayTlsSettingsProps {
  tls: GatewayTlsConfig
  /** When the selected certificate expires, if known. */
  expiresAt: string | null | undefined
  listenHosts: string[]
  onChange: (tls: GatewayTlsConfig) => void
}

export function GatewayTlsSettings({ tls, expiresAt, listenHosts, onChange }: GatewayTlsSettingsProps) {
  const [generating, setGenerating] = useState(false)

  const generateCertificate = async () => {
    if (tls.mode !== "pem") return
    setGenerating(true)
    try {
      const generated = await invoke<GatewayTlsConfig>("generate_gateway_tls_certificate", {
        listenHosts,
        hostname: tls.hostname?.trim() || null,
      } satisfies GenerateGatewayTlsCertificateParams)
      onChange(generated)
      toast.success("Certificate generated. Save & Restart to use it.")
    } catch (error) {
      toast.error(String(error))
    } finally {
      setGenerating(false)
    }
  }

  const browse = async (field: "certificate_path" | "private_key_path") => {
    if (tls.mode !== "pem") return
    try {
      const path = await pickPath({ multiple: false, directory: false })
      if (path) onChange({ ...tls, [field]: path, trust_certificate_path: null })
    } catch (error) {
      toast.error(String(error))
    }
  }

  return (
    <fieldset className="space-y-3 border-t pt-4" disabled={generating}>
      <legend className="text-sm font-medium">HTTPS</legend>
      <label className="flex items-center gap-2 text-sm">
        <Checkbox
          checked={tls.mode === "pem"}
          onCheckedChange={checked => onChange(checked === true ? {
            mode: "pem",
            certificate_path: "",
            private_key_path: "",
            hostname: null,
            trust_certificate_path: null,
            allow_remote_http: false,
          } : { mode: "off" })}
        />
        Enable HTTPS on the gateway port
      </label>

      {tls.mode === "pem" && (
        <>
          <div className="space-y-2">
            <Label htmlFor="gateway-tls-hostname">HTTPS hostname or IP (optional)</Label>
            <Input
              id="gateway-tls-hostname"
              placeholder="machine.tailnet.ts.net"
              value={tls.hostname ?? ""}
              onChange={event => onChange({ ...tls, hostname: event.target.value || null })}
            />
            <p className="text-xs text-muted-foreground">
              Clients must use a name or IP covered by the certificate. Enter your full Tailscale DNS name to display its HTTPS URL.
            </p>
          </div>

          {([
            ["certificate_path", "Certificate chain (PEM)"],
            ["private_key_path", "Private key (PEM)"],
          ] as const).map(([field, label]) => (
            <div key={field} className="space-y-2">
              <Label htmlFor={field}>{label}</Label>
              <div className="flex gap-2">
                <Input id={field} value={tls[field]} onChange={event => onChange({
                  ...tls,
                  [field]: event.target.value,
                  trust_certificate_path: null,
                })} />
                <Button type="button" variant="outline" onClick={() => void browse(field)} aria-label={`Browse for ${label}`}>
                  Browse
                </Button>
              </div>
            </div>
          ))}

          {expiresAt && <CertificateExpiry expiresAt={expiresAt} />}

          <Button type="button" size="sm" variant="outline" disabled={generating} onClick={() => void generateCertificate()}>
            {generating ? "Generating…" : "Generate local certificate"}
          </Button>
          {tls.trust_certificate_path && (
            <p className="break-all text-xs text-muted-foreground">
              Trust this CA on each client device <code>{tls.trust_certificate_path}</code>
            </p>
          )}
          <details className="space-y-2 text-xs text-muted-foreground">
            <summary className="cursor-pointer font-medium">Use a Tailscale certificate</summary>
            <p>Enable HTTPS certificates in your tailnet’s DNS settings. Run <code>tailscale cert</code> with the full Tailscale DNS name of <MachineName local="this machine" />, then choose the resulting certificate and key here. After renewing, restart the gateway to load the new files.</p>
          </details>
          <label className="flex items-center gap-2 text-sm">
            <Checkbox checked={tls.allow_remote_http} onCheckedChange={checked => onChange({
              ...tls,
              allow_remote_http: checked === true,
            })} />
            Allow unencrypted HTTP from other devices
          </label>
          <p className="text-xs text-muted-foreground">
            Local HTTP and HTTPS share the port. Remote connections require HTTPS unless you enable unencrypted HTTP.
          </p>
        </>
      )}
    </fieldset>
  )
}

function CertificateExpiry({ expiresAt }: { expiresAt: string }) {
  const expiry = new Date(expiresAt)
  const remaining = expiry.getTime() - Date.now()
  const date = expiry.toLocaleDateString()
  if (remaining >= EXPIRY_NOTICE_MS) {
    return <p className="text-xs text-muted-foreground">The certificate is valid until {date}.</p>
  }
  return (
    <p className="text-xs text-destructive">
      The certificate {remaining <= 0 ? "expired" : "expires"} on {date}. Renew it, or generate a new one and trust its CA on each client device.
    </p>
  )
}
