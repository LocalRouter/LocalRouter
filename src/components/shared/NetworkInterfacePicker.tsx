import { useEffect, useState, type ReactNode } from "react"
import { invoke } from "@tauri-apps/api/core"
import { Checkbox } from "@/components/ui/checkbox"
import { selectHost } from "@/lib/control-settings"
import type { NetworkInterface } from "@/types/tauri-commands"

/** Chooses the addresses of the server's machine that a listener uses. */
export function NetworkInterfacePicker({
  hosts,
  onChange,
  help,
}: {
  hosts: string[]
  onChange: (hosts: string[]) => void
  help: ReactNode
}) {
  const [interfaces, setInterfaces] = useState<NetworkInterface[]>([])

  useEffect(() => {
    const load = () =>
      void invoke<NetworkInterface[]>("get_network_interfaces")
        .then(setInterfaces)
        .catch((error) => console.error("Failed to load network interfaces:", error))
    load()
    // A network may have been joined meanwhile.
    window.addEventListener("focus", load)
    return () => window.removeEventListener("focus", load)
  }, [])

  const absent = hosts.filter((host) => !interfaces.some((iface) => iface.ip === host))
  const options = [
    ...interfaces.map((iface) => ({ ip: iface.ip, label: `${iface.name} (${iface.ip})` })),
    ...absent.map((ip) => ({ ip, label: `${ip} (not listed)` })),
  ]
  return (
    <fieldset className="space-y-2">
      <legend className="text-sm font-medium">Network Interfaces</legend>
      {options.map(({ ip, label }) => (
        <label key={ip} className="flex items-center gap-2 text-sm">
          <Checkbox
            checked={hosts.includes(ip)}
            onCheckedChange={(checked) => onChange(selectHost(hosts, ip, checked === true))}
          />
          {label}
        </label>
      ))}
      <p className="text-xs text-muted-foreground">{help}</p>
      {hosts.length === 0 && <p className="text-xs text-destructive">Select at least one network interface.</p>}
    </fieldset>
  )
}
