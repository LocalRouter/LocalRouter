import { useState, useEffect } from "react"
import { invoke } from "@tauri-apps/api/core"
import { check, Update } from "@tauri-apps/plugin-updater"
import { relaunch } from "@tauri-apps/plugin-process"
import { installUpdate } from "@/lib/install-update"
import { toast } from "sonner"
import { open } from "@tauri-apps/plugin-shell"
import { RefreshCw, Download, ExternalLink, SkipForward, Package } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardHeader, CardTitle, CardDescription } from "@/components/ui/Card"
import { Badge } from "@/components/ui/Badge"
import { Label } from "@/components/ui/label"
import { Progress } from "@/components/ui/progress"
import { Switch } from "@/components/ui/Toggle"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/Select"
import ReactMarkdown from "react-markdown"
import { markdownLinkComponents } from "@/components/shared/MarkdownLink"
import type { InstallSourceInfo, UpdateConfig, UpdateUpdateConfigParams } from "@/types/tauri-commands"

function DownloadPageButton({ url }: { url?: string | null }) {
  if (!url) return null
  return (
    <Button onClick={() => open(url).catch(() => toast.error("Failed to open the download page"))}>
      <ExternalLink className="h-4 w-4 mr-2" />
      Open Download Page
    </Button>
  )
}

export function UpdatesTab() {
  const [currentVersion, setCurrentVersion] = useState<string>("")
  const [updateConfig, setUpdateConfig] = useState<UpdateConfig>({
    mode: "automatic",
    check_interval_days: 7,
    auto_install: false,
  })
  const [isChecking, setIsChecking] = useState(false)
  const [checkError, setCheckError] = useState<string | null>(null)
  const [updateAvailable, setUpdateAvailable] = useState<Update | null>(null)
  const [skippedUpdate, setSkippedUpdate] = useState<Update | null>(null)
  const [isDownloading, setIsDownloading] = useState(false)
  const [downloadProgress, setDownloadProgress] = useState(0)
  const [installSource, setInstallSource] = useState<InstallSourceInfo | null>(null)

  // A package manager owning this install means the in-app updater must stay
  // out of the way: self-updating on top of brew/dpkg/flatpak leaves the
  // package manager describing a version that is no longer on disk.
  const canInstall = installSource?.self_updatable ?? true
  const installsUnattended = installSource?.installs_unattended ?? true
  // With some of them nobody else announces new versions.
  const canCheck = installSource?.checks_for_updates ?? true

  useEffect(() => {
    loadCurrentVersion()
    loadUpdateConfig()
    loadInstallSource()
  }, [])

  // Deliberately separate from the mount effect above: the automatic check
  // must not fire until we know whether a package manager owns this install.
  useEffect(() => {
    if (installSource?.checks_for_updates) {
      checkForUpdatesOnMount()
    }
  }, [installSource])

  const loadInstallSource = async () => {
    try {
      setInstallSource(await invoke<InstallSourceInfo>("get_install_source"))
    } catch (err) {
      console.error("Failed to detect install source:", err)
      // Fall back to the pre-existing behaviour rather than locking the user
      // out of updating entirely.
      setInstallSource({
        source: "direct",
        label: "Direct download",
        self_updatable: true,
        checks_for_updates: true,
        installs_unattended: true,
        download_url: null,
        upgrade_command: null,
      })
    }
  }

  const loadCurrentVersion = async () => {
    try {
      const version = await invoke<string>("get_app_version")
      setCurrentVersion(version)
    } catch (err) {
      console.error("Failed to get app version:", err)
    }
  }

  const loadUpdateConfig = async () => {
    try {
      const config = await invoke<UpdateConfig>("get_update_config")
      setUpdateConfig(config)
    } catch (err) {
      console.error("Failed to load update config:", err)
    }
  }

  const checkForUpdatesOnMount = async () => {
    try {
      const config = await invoke<UpdateConfig>("get_update_config")
      if (config.mode === "automatic") {
        setTimeout(() => {
          handleCheckForUpdates()
        }, 500)
      }
    } catch (err) {
      console.error("Failed to check update config:", err)
    }
  }

  const handleCheckForUpdates = async () => {
    setIsChecking(true)
    setCheckError(null)

    try {
      const update = await check()

      await invoke("mark_update_check_performed")

      if (update?.available) {
        if (updateConfig.skipped_version === update.version) {
          toast.success("Update available (previously skipped)")
          setUpdateAvailable(null)
          setSkippedUpdate(update)
          await invoke("set_update_notification", { available: false })
        } else {
          setUpdateAvailable(update)
          setSkippedUpdate(null)
          toast.success(`New version ${update.version} available!`)
          await invoke("set_update_notification", { available: true })
        }
      } else {
        setUpdateAvailable(null)
        setSkippedUpdate(null)
        toast.success("Already up to date")
        await invoke("set_update_notification", { available: false })
      }
    } catch (err: any) {
      const errorMessage = err?.message || (typeof err === 'string' ? err : JSON.stringify(err)) || "Unknown error"
      setCheckError(errorMessage)
      toast.error(`Check failed: ${errorMessage}`)
    } finally {
      setIsChecking(false)
    }
  }

  const handleUpdateNow = async () => {
    if (!updateAvailable) return

    setIsDownloading(true)

    try {
      await installUpdate(updateAvailable, (event) => {
        switch (event.event) {
          case "Started":
            setDownloadProgress(0)
            break
          case "Progress":
            setDownloadProgress((prev) => Math.min(prev + 5, 95))
            break
          case "Finished":
            setDownloadProgress(100)
            break
        }
      })

      toast.success("Update installed! Restarting...")
      await invoke("set_update_notification", { available: false })

      setTimeout(async () => {
        await relaunch()
      }, 2000)
    } catch (err: any) {
      const errorMessage = err?.message || (typeof err === 'string' ? err : JSON.stringify(err)) || "Unknown error"
      toast.error(`Update failed: ${errorMessage}`)
      setIsDownloading(false)
    }
  }

  const handleSkipVersion = async () => {
    if (!updateAvailable) return

    try {
      await invoke("skip_update_version", { version: updateAvailable.version })
      setSkippedUpdate(updateAvailable)
      setUpdateAvailable(null)
      toast.success(`Skipped version ${updateAvailable.version}`)
      loadUpdateConfig()
    } catch (err: any) {
      const errorMessage = err?.message || (typeof err === 'string' ? err : JSON.stringify(err)) || "Unknown error"
      toast.error(`Failed to skip version: ${errorMessage}`)
    }
  }

  const handleInstallSkippedVersion = async () => {
    if (!skippedUpdate) return

    // Clear the skipped version in config
    try {
      await invoke("skip_update_version", { version: null })
      await loadUpdateConfig()
    } catch (err: any) {
      const errorMessage = err?.message || (typeof err === 'string' ? err : JSON.stringify(err)) || "Unknown error"
      toast.error(`Failed to clear skipped version: ${errorMessage}`)
      return
    }

    // Move skipped update to regular update and start install
    setUpdateAvailable(skippedUpdate)
    setSkippedUpdate(null)
    await invoke("set_update_notification", { available: true })

    // Start the download immediately
    setIsDownloading(true)

    try {
      await installUpdate(skippedUpdate, (event) => {
        switch (event.event) {
          case "Started":
            setDownloadProgress(0)
            break
          case "Progress":
            setDownloadProgress((prev) => Math.min(prev + 5, 95))
            break
          case "Finished":
            setDownloadProgress(100)
            break
        }
      })

      toast.success("Update installed! Restarting...")
      await invoke("set_update_notification", { available: false })

      setTimeout(async () => {
        await relaunch()
      }, 2000)
    } catch (err: any) {
      const errorMessage = err?.message || (typeof err === 'string' ? err : JSON.stringify(err)) || "Unknown error"
      toast.error(`Update failed: ${errorMessage}`)
      setIsDownloading(false)
    }
  }

  const handleUpdateConfig = async (updates: Partial<UpdateConfig>) => {
    const newConfig = { ...updateConfig, ...updates }

    try {
      await invoke("update_update_config", {
        mode: newConfig.mode,
        checkIntervalDays: newConfig.check_interval_days,
        autoInstall: newConfig.auto_install,
      } satisfies UpdateUpdateConfigParams)
      setUpdateConfig(newConfig)
      toast.success("Settings saved")
    } catch (err: any) {
      const errorMessage = err?.message || (typeof err === 'string' ? err : JSON.stringify(err)) || "Unknown error"
      toast.error(`Failed to save settings: ${errorMessage}`)
    }
  }

  const formatLastCheck = (lastCheck?: string | null) => {
    if (!lastCheck) return "Never"

    try {
      const date = new Date(lastCheck)
      const now = new Date()
      const diffMs = now.getTime() - date.getTime()
      const diffDays = Math.floor(diffMs / (1000 * 60 * 60 * 24))

      if (diffDays === 0) return "Today"
      if (diffDays === 1) return "1 day ago"
      if (diffDays < 7) return `${diffDays} days ago`
      if (diffDays < 30) {
        const weeks = Math.floor(diffDays / 7)
        return weeks === 1 ? "1 week ago" : `${weeks} weeks ago`
      }
      const months = Math.floor(diffDays / 30)
      return months === 1 ? "1 month ago" : `${months} months ago`
    } catch {
      return "Never"
    }
  }

  return (
    <div className="space-y-6 max-w-2xl">
      {/* Version & Check */}
      <Card>
        <CardContent className="pt-6">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-6">
              <div>
                <p className="text-xs text-muted-foreground">Current Version</p>
                <p className="text-lg font-bold">{currentVersion || "Loading..."}</p>
              </div>
              {updateAvailable && (
                <div>
                  <p className="text-xs text-muted-foreground">Latest Version</p>
                  <p className="text-lg font-bold text-blue-600">
                    {updateAvailable.version}
                  </p>
                </div>
              )}
            </div>
            <div className="flex items-center gap-3">
              {!canInstall && (
                <Badge variant="outline" className="gap-1">
                  <Package className="h-3 w-3" />
                  Installed via {installSource?.label}
                </Badge>
              )}
              {canCheck && (
                <>
                  <span className="text-xs text-muted-foreground">
                    Last checked: {formatLastCheck(updateConfig.last_check)}
                  </span>
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={handleCheckForUpdates}
                    disabled={isChecking || isDownloading}
                  >
                    <RefreshCw className={`h-3 w-3 mr-1 ${isChecking ? "animate-spin" : ""}`} />
                    {isChecking ? "Checking..." : "Check Now"}
                  </Button>
                </>
              )}
            </div>
          </div>
          {checkError && (
            <p className="text-xs text-red-500 mt-2">{checkError}</p>
          )}
        </CardContent>
      </Card>

      {/* Managed by a package manager */}
      {!canCheck && (
        <Card>
          <CardHeader className="pb-3">
            <CardTitle className="text-sm flex items-center gap-2">
              <Package className="h-4 w-4" />
              Updates are managed by {installSource?.label}
            </CardTitle>
            <CardDescription>
              LocalRouter was installed by a package manager, so its built-in
              updater is turned off. Updating in place would leave{" "}
              {installSource?.label} recording a version that is no longer
              installed.
            </CardDescription>
          </CardHeader>
          {installSource?.upgrade_command && (
            <CardContent>
              <p className="text-xs text-muted-foreground mb-2">
                To upgrade, run:
              </p>
              <pre className="text-xs bg-muted rounded-lg p-3 overflow-x-auto">
                <code>{installSource.upgrade_command}</code>
              </pre>
            </CardContent>
          )}
        </Card>
      )}

      {/* Update Available */}
      {updateAvailable && !isDownloading && (
        <Card className="border-blue-500/50">
          <CardHeader className="pb-3">
            <div className="flex items-center justify-between">
              <CardTitle className="text-sm text-blue-600">
                Update Available: {updateAvailable.version}
              </CardTitle>
              {updateAvailable.date && (
                <Badge variant="outline">
                  {new Date(updateAvailable.date).toLocaleDateString()}
                </Badge>
              )}
            </div>
          </CardHeader>
          <CardContent className="space-y-4">
            {updateAvailable.body && (
              <div className="prose prose-sm dark:prose-invert max-w-none p-3 bg-muted rounded-lg max-h-48 overflow-y-auto">
                <ReactMarkdown components={markdownLinkComponents}>{updateAvailable.body}</ReactMarkdown>
              </div>
            )}

            {!canInstall && (
              <p className="text-sm text-muted-foreground">
                Download the new version and install it over this one.
              </p>
            )}

            <div className="flex gap-2">
              {canInstall ? (
                <Button onClick={handleUpdateNow}>
                  <Download className="h-4 w-4 mr-2" />
                  Update Now
                </Button>
              ) : (
                <DownloadPageButton url={installSource?.download_url} />
              )}
              <Button variant="outline" onClick={handleSkipVersion}>
                <SkipForward className="h-4 w-4 mr-2" />
                Skip This Version
              </Button>
            </div>
          </CardContent>
        </Card>
      )}

      {/* Skipped Update Available */}
      {skippedUpdate && !updateAvailable && !isDownloading && (
        <Card className="border-amber-500/50">
          <CardHeader className="pb-3">
            <div className="flex items-center justify-between">
              <CardTitle className="text-sm text-amber-600 dark:text-amber-500">
                Skipped Update: {skippedUpdate.version}
              </CardTitle>
              {skippedUpdate.date && (
                <Badge variant="outline">
                  {new Date(skippedUpdate.date).toLocaleDateString()}
                </Badge>
              )}
            </div>
            <CardDescription>
              You previously skipped this version. You can still get it now.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            {skippedUpdate.body && (
              <div className="prose prose-sm dark:prose-invert max-w-none p-3 bg-muted rounded-lg max-h-48 overflow-y-auto">
                <ReactMarkdown components={markdownLinkComponents}>{skippedUpdate.body}</ReactMarkdown>
              </div>
            )}

            {canInstall ? (
              <Button onClick={handleInstallSkippedVersion}>
                <Download className="h-4 w-4 mr-2" />
                Install Anyway
              </Button>
            ) : (
              <DownloadPageButton url={installSource?.download_url} />
            )}
          </CardContent>
        </Card>
      )}

      {/* Download Progress */}
      {isDownloading && (
        <Card>
          <CardHeader className="pb-3">
            <CardTitle className="text-sm">Installing Update...</CardTitle>
          </CardHeader>
          <CardContent className="space-y-2">
            <Progress value={downloadProgress} />
            <p className="text-xs text-muted-foreground text-center">
              {Math.round(downloadProgress)}%
            </p>
          </CardContent>
        </Card>
      )}

      {/* Update Settings (inline) — meaningless when no check will ever run. */}
      <Card className={canCheck ? undefined : "hidden"}>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm">Update Settings</CardTitle>
          <CardDescription>
            Configure how LocalRouter checks for updates
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="flex items-center justify-between">
            <div className="space-y-0.5">
              <Label>Automatically check for updates</Label>
              <p className="text-xs text-muted-foreground">
                Check for new versions in the background
              </p>
            </div>
            <Switch
              checked={updateConfig.mode === "automatic"}
              onCheckedChange={(checked) =>
                handleUpdateConfig({ mode: checked ? "automatic" : "manual" })
              }
            />
          </div>

          {updateConfig.mode === "automatic" && (
            <div className="flex items-center justify-between">
              <div className="space-y-0.5">
                <Label>Check interval</Label>
                <p className="text-xs text-muted-foreground">
                  How often to check for new versions
                </p>
              </div>
              <Select
                value={updateConfig.check_interval_days.toString()}
                onValueChange={(value) =>
                  handleUpdateConfig({ check_interval_days: parseInt(value) })
                }
              >
                <SelectTrigger className="w-[180px]">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="1">Every day</SelectItem>
                  <SelectItem value="7">Every 7 days</SelectItem>
                  <SelectItem value="14">Every 14 days</SelectItem>
                  <SelectItem value="30">Every 30 days</SelectItem>
                </SelectContent>
              </Select>
            </div>
          )}

          {updateConfig.mode === "automatic" && canInstall && (
            <div className="flex items-center justify-between">
              <div className="space-y-0.5">
                <Label>Install updates when idle</Label>
                <p className="text-xs text-muted-foreground">
                  {installsUnattended
                    ? "Install new versions and restart after 5 hours without any client requests"
                    : "Not available with the .msi: Windows asks for an administrator before each update. The .exe installer updates without asking."}
                </p>
              </div>
              <Switch
                checked={updateConfig.auto_install && installsUnattended}
                disabled={!installsUnattended}
                onCheckedChange={(checked) =>
                  handleUpdateConfig({ auto_install: checked })
                }
              />
            </div>
          )}
        </CardContent>
      </Card>

    </div>
  )
}
