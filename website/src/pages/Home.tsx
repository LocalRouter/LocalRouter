import { SecretPlaceholderDiagram } from '@/components/SecretPlaceholderDiagram'
import { Link } from 'react-router-dom'
import { Button } from '@/components/ui/Button'
import { Logo } from '@/components/Logo'
import { FirewallApprovalDemo } from '@/components/FirewallApprovalDemo'
import { GuardrailApprovalDemo } from '@/components/GuardrailApprovalDemo'
import { SecretScanApprovalDemo } from '@/components/SecretScanApprovalDemo'
import { FreeTierFallbackDemo } from '@/components/FreeTierFallbackDemo'
import { ElicitationDemo } from '@/components/ElicitationDemo'
import McpViaLlmDiagram from '@/components/McpViaLlmDiagram'
import {
  Shield,
  ShieldCheck,
  Check,
  Key,
  Route,
  Wrench,
  FlaskConical,
  Sparkles,
  Blocks,
  Store,
  Search,
  Terminal,
  Coins,
  Database,
  Minimize2,
  ArrowDown,
  ArrowRight,
  Zap,
  KeyRound,
  MessagesSquare,
  Brain,
  Activity,
  Bug,
  Settings2,
  RefreshCw,
  Globe,
  Network,
  Server,
  Repeat,
  Scale,
  BellRing,
  ArrowLeftRight,
  Eye,
  Pencil,
} from 'lucide-react'

export default function Home() {
  return (
    <div className="flex flex-col">
      {/* Hero */}
      <section className="relative overflow-hidden bg-gradient-to-b from-muted/50 to-background">
        <div className="mx-auto max-w-7xl px-4 py-24 sm:px-6 sm:py-32 lg:px-8">
          <div className="mx-auto max-w-3xl text-center">
            <h1 className="text-4xl font-bold tracking-tight sm:text-5xl lg:text-6xl">
              Swiss Army Knife
              <br />
              for <span className="text-primary">AI Apps</span>.
            </h1>
            <p className="mt-6 text-lg text-muted-foreground sm:text-xl">
              LocalRouter is a free, open-source desktop app for centrally managing <span className="text-primary">LLMs</span>, <span className="text-primary">MCPs</span>, and <span className="text-primary">Skills</span>.
            </p>
            <div className="mt-8 flex flex-wrap items-center justify-center gap-x-6 gap-y-2 text-sm text-muted-foreground">
              <span className="flex items-center gap-1.5"><RefreshCw className="h-4 w-4 text-violet-500" /> Routing</span>
              <span className="flex items-center gap-1.5"><ShieldCheck className="h-4 w-4 text-rose-500" />Protect</span>
              <span className="flex items-center gap-1.5"><Activity className="h-4 w-4 text-emerald-500" /> Monitor</span>
              <span className="flex items-center gap-1.5"><Bug className="h-4 w-4 text-amber-500" /> Debug</span>
              <span className="flex items-center gap-1.5"><Settings2 className="h-4 w-4 text-blue-500" /> Modify</span>
            </div>
            <div className="mt-10 flex flex-col items-center justify-center gap-4 sm:flex-row">
              <Button asChild size="xl">
                <Link to="/download">
                  Download
                  <span className="ml-3 flex items-center gap-1.5">
                    <img src="/icons/apple.svg" alt="macOS" className="h-4 w-4 fill-current" style={{ filter: 'invert(1)' }} />
                    <img src="/icons/microsoft-windows.svg" alt="Windows" className="h-4 w-4 fill-current" style={{ filter: 'invert(1)' }} />
                    <img src="/icons/penguin.svg" alt="Linux" className="h-4 w-4 fill-current" style={{ filter: 'invert(1)' }} />
                  </span>
                </Link>
              </Button>
              <Button asChild variant="outline" size="xl">
                <a
                  href="https://github.com/LocalRouter/LocalRouter"
                  target="_blank"
                  rel="noopener noreferrer"
                >
                  Source code
                  <span className="ml-3 flex items-center gap-1.5">
                    <img src="/icons/github.svg" alt="Github" className="h-4 w-4 fill-current" style={{ filter: 'invert(1)' }} />
                  </span>
                </a>
              </Button>
            </div>
            <p className="mt-6 text-sm text-muted-foreground sm:text-md italic">
              Built with Claude and a hammer.
            </p>
          </div>

          {/* Connection Graph Visual */}
          <div className="relative mx-auto mt-16 w-full max-w-5xl aspect-[1000/550]">
            {/* SVG Connection Lines */}
            <svg className="absolute inset-0 w-full h-full pointer-events-none" viewBox="0 0 1000 550" preserveAspectRatio="none">
              {/* Left to center connections - nodes at 20%, 34%, 48%, 62% (y: 110, 187, 264, 341) */}
              <path d="M 120 110 Q 280 110 470 275" stroke="url(#gradient-blue)" strokeWidth="2" fill="none" className="animate-pulse-flow" />
              <path d="M 120 187 Q 260 187 470 275" stroke="url(#gradient-blue)" strokeWidth="2" fill="none" className="animate-pulse-flow" style={{ animationDelay: '0.3s' }} />
              <path d="M 120 264 Q 260 264 470 275" stroke="url(#gradient-blue)" strokeWidth="2" fill="none" className="animate-pulse-flow" style={{ animationDelay: '0.6s' }} />
              <path d="M 120 341 Q 280 341 470 275" stroke="url(#gradient-blue)" strokeWidth="2" fill="none" className="animate-pulse-flow" style={{ animationDelay: '0.9s' }} />

              {/* Center to right-top connections - nodes at 18%, 30% (y: 99, 165) */}
              <path d="M 530 275 Q 700 99 880 99" stroke="url(#gradient-violet)" strokeWidth="2" fill="none" className="animate-pulse-flow" style={{ animationDelay: '0.2s' }} />
              <path d="M 530 275 Q 700 165 880 165" stroke="url(#gradient-violet)" strokeWidth="2" fill="none" className="animate-pulse-flow" style={{ animationDelay: '0.5s' }} />

              {/* Center to right-bottom connections - nodes at 74%, 86% (y: 407, 473) */}
              <path d="M 530 275 Q 700 407 880 407" stroke="url(#gradient-emerald)" strokeWidth="2" fill="none" className="animate-pulse-flow" style={{ animationDelay: '0.4s' }} />
              <path d="M 530 275 Q 700 473 880 473" stroke="url(#gradient-emerald)" strokeWidth="2" fill="none" className="animate-pulse-flow" style={{ animationDelay: '0.7s' }} />

              {/* Center to permission dialog - at 35%, 92% (x: 350, y: 506) */}
              <path d="M 470 310 Q 400 420 350 506" stroke="url(#gradient-orange)" strokeWidth="2" fill="none" className="animate-pulse-flow" style={{ animationDelay: '0.1s' }} />

              {/* Gradients */}
              <defs>
                <linearGradient id="gradient-blue" x1="0%" y1="0%" x2="100%" y2="0%">
                  <stop offset="0%" stopColor="#3b82f6" stopOpacity="0.3" />
                  <stop offset="50%" stopColor="#3b82f6" stopOpacity="0.8" />
                  <stop offset="100%" stopColor="#8b5cf6" stopOpacity="0.5" />
                </linearGradient>
                <linearGradient id="gradient-violet" x1="0%" y1="0%" x2="100%" y2="0%">
                  <stop offset="0%" stopColor="#8b5cf6" stopOpacity="0.5" />
                  <stop offset="50%" stopColor="#8b5cf6" stopOpacity="0.8" />
                  <stop offset="100%" stopColor="#8b5cf6" stopOpacity="0.3" />
                </linearGradient>
                <linearGradient id="gradient-emerald" x1="0%" y1="0%" x2="100%" y2="0%">
                  <stop offset="0%" stopColor="#10b981" stopOpacity="0.5" />
                  <stop offset="50%" stopColor="#10b981" stopOpacity="0.8" />
                  <stop offset="100%" stopColor="#10b981" stopOpacity="0.3" />
                </linearGradient>
                <linearGradient id="gradient-orange" x1="0%" y1="0%" x2="0%" y2="100%">
                  <stop offset="0%" stopColor="#f97316" stopOpacity="0.5" />
                  <stop offset="50%" stopColor="#f97316" stopOpacity="0.8" />
                  <stop offset="100%" stopColor="#f97316" stopOpacity="0.3" />
                </linearGradient>
              </defs>
            </svg>

            {/* Left side label - anchored from bottom to stay above first node */}
            <div className="absolute left-[5%] top-[20%] -translate-y-full pb-8 text-left">
              <span className="text-[8px] sm:text-xs font-medium text-blue-500 uppercase tracking-wide">Works With</span>
              <h3 className="text-[10px] sm:text-lg font-semibold leading-tight">AI Apps</h3>
            </div>

            {/* Left Apps - spread from 20% to 62% */}
            <div className="absolute left-[5%] top-[20%] -translate-y-1/2">
              <div className="flex items-center gap-1 sm:gap-2 px-1.5 sm:px-3 py-1 sm:py-2 rounded-lg bg-blue-500/10 border border-blue-500/30 shadow-sm backdrop-blur-sm">
                <img src="/icons/anthropic.svg" alt="Claude Code" className="h-4 w-4 sm:h-6 sm:w-6" />
                <span className="text-xs sm:text-sm font-medium hidden sm:inline">Claude Code</span>
              </div>
            </div>
            <div className="absolute left-[5%] top-[34%] -translate-y-1/2">
              <div className="flex items-center gap-1 sm:gap-2 px-1.5 sm:px-3 py-1 sm:py-2 rounded-lg bg-blue-500/10 border border-blue-500/30 shadow-sm backdrop-blur-sm">
                <img src="/icons/cursor.svg" alt="Cursor" className="h-4 w-4 sm:h-6 sm:w-6" />
                <span className="text-xs sm:text-sm font-medium hidden sm:inline">Cursor</span>
              </div>
            </div>
            <div className="absolute left-[5%] top-[48%] -translate-y-1/2">
              <div className="flex items-center gap-1 sm:gap-2 px-1.5 sm:px-3 py-1 sm:py-2 rounded-lg bg-blue-500/10 border border-blue-500/30 shadow-sm backdrop-blur-sm">
                <div className="h-4 w-4 sm:h-6 sm:w-6 rounded bg-gradient-to-br from-indigo-500 to-purple-600 flex items-center justify-center text-white font-bold text-[8px] sm:text-xs">{'</>'}</div>
                <span className="text-xs sm:text-sm font-medium hidden sm:inline">OpenCode</span>
              </div>
            </div>
            <div className="absolute left-[5%] top-[62%] -translate-y-1/2">
              <div className="flex items-center gap-1 sm:gap-2 px-1.5 sm:px-3 py-1 sm:py-2 rounded-lg bg-blue-500/10 border border-blue-500/30 shadow-sm backdrop-blur-sm">
                <img src="/icons/open-webui.png" alt="Open WebUI" className="h-4 w-4 sm:h-6 sm:w-6" />
                <span className="text-xs sm:text-sm font-medium hidden sm:inline">Open WebUI</span>
              </div>
            </div>
            <div className="absolute left-[5%] top-[74%] text-muted-foreground text-xs hidden sm:block">
              + any OpenAI-compatible app
            </div>

            {/* Center: LocalRouter Hub */}
            <div className="absolute left-1/2 top-1/2 -translate-x-1/2 -translate-y-1/2 z-10">
              <div className="relative rounded-xl sm:rounded-2xl border-2 border-primary bg-gradient-to-br from-primary/20 to-violet-500/20 p-2 sm:p-5 shadow-2xl backdrop-blur">
                <div className="text-center">
                  <div className="h-8 w-8 sm:h-14 sm:w-14 rounded-lg sm:rounded-xl bg-gradient-to-br from-primary to-violet-600 flex items-center justify-center mx-auto mb-1 sm:mb-2 shadow-lg">
                    <Logo className="h-5 w-auto sm:h-9 text-white" />
                  </div>
                  <div className="font-bold text-[10px] sm:text-base">LocalRouter</div>
                </div>
              </div>
            </div>

            {/* Permission Dialog */}
            <div className="absolute left-[35%] top-[92%] -translate-y-1/2 -translate-x-1/2 z-10">
              <div className="rounded-lg sm:rounded-xl border border-orange-500/30 bg-orange-500/10 p-1 sm:p-4 shadow-sm backdrop-blur-sm">
                <div className="flex items-center gap-1 sm:gap-2 mb-0.5 sm:mb-2">
                  <Shield className="h-2 w-2 sm:h-4 sm:w-4 text-orange-500" />
                  <span className="text-orange-600 dark:text-orange-400 text-[6px] sm:text-xs font-medium uppercase tracking-wide">Permission Request</span>
                </div>
                <div className="text-foreground text-[7px] sm:text-sm mb-1 sm:mb-3">
                  <span className="text-blue-600 dark:text-blue-400 font-medium">Claude Code</span> wants <span className="text-emerald-600 dark:text-emerald-400 font-medium">GitHub</span>
                </div>
                <div className="flex gap-0.5 sm:gap-2">
                  <div className="px-1 sm:px-3 py-0.5 sm:py-1 rounded bg-emerald-500/20 text-emerald-600 dark:text-emerald-400 text-[6px] sm:text-xs font-medium">
                    Allow
                  </div>
                  <div className="px-1 sm:px-3 py-0.5 sm:py-1 rounded bg-red-500/20 text-red-600 dark:text-red-400 text-[6px] sm:text-xs font-medium">
                    Deny
                  </div>
                </div>
              </div>
            </div>

            {/* Right side - LLM Providers label - anchored from bottom */}
            <div className="absolute right-[5%] top-[18%] -translate-y-full pb-8 text-right">
              <span className="text-[8px] sm:text-xs font-medium text-violet-500 uppercase tracking-wide">Connects to</span>
              <h3 className="text-[10px] sm:text-lg font-semibold leading-tight">Any LLM Provider</h3>
            </div>

            {/* Right LLM Providers - spread from 18% to 36% */}
            <div className="absolute right-[5%] top-[18%] -translate-y-1/2">
              <div className="flex items-center gap-1 sm:gap-2 px-1.5 sm:px-3 py-1 sm:py-2 rounded-lg bg-violet-500/10 border border-violet-500/30 shadow-sm backdrop-blur-sm">
                <img src="/icons/chatgpt.svg" alt="OpenAI" className="h-4 w-4 sm:h-6 sm:w-6" />
                <span className="text-xs sm:text-sm font-medium hidden sm:inline">OpenAI</span>
              </div>
            </div>
            <div className="absolute right-[5%] top-[30%] -translate-y-1/2">
              <div className="flex items-center gap-1 sm:gap-2 px-1.5 sm:px-3 py-1 sm:py-2 rounded-lg bg-violet-500/10 border border-violet-500/30 shadow-sm backdrop-blur-sm">
                <img src="/icons/ollama.svg" alt="Ollama" className="h-4 w-4 sm:h-6 sm:w-6" />
                <span className="text-xs sm:text-sm font-medium hidden sm:inline">Ollama</span>
              </div>
            </div>
            <div className="absolute right-[5%] top-[40%] text-muted-foreground text-xs text-right hidden sm:block">
              + Anthropic, Gemini, more...
            </div>

            {/* Right side - MCP Servers label - anchored from bottom */}
            <div className="absolute right-[5%] top-[74%] -translate-y-full pb-8 text-right">
              <span className="text-[8px] sm:text-xs font-medium text-emerald-500 uppercase tracking-wide">Connects to</span>
              <h3 className="text-[10px] sm:text-lg font-semibold leading-tight">Any MCP / Skill</h3>
            </div>

            {/* Right MCP Servers - spread from 74% to 96% */}
            <div className="absolute right-[5%] top-[74%] -translate-y-1/2">
              <div className="flex items-center gap-1 sm:gap-2 px-1.5 sm:px-3 py-1 sm:py-2 rounded-lg bg-emerald-500/10 border border-emerald-500/30 shadow-sm backdrop-blur-sm">
                <img src="/icons/github.svg" alt="GitHub" className="h-4 w-4 sm:h-6 sm:w-6" />
                <span className="text-xs sm:text-sm font-medium hidden sm:inline">GitHub</span>
              </div>
            </div>
            <div className="absolute right-[5%] top-[86%] -translate-y-1/2">
              <div className="flex items-center gap-1 sm:gap-2 px-1.5 sm:px-3 py-1 sm:py-2 rounded-lg bg-emerald-500/10 border border-emerald-500/30 shadow-sm backdrop-blur-sm">
                <Blocks className="h-4 w-4 sm:h-6 sm:w-6 text-emerald-400" />
                <span className="text-xs sm:text-sm font-medium hidden sm:inline">Project Manager</span>
              </div>
            </div>
            <div className="absolute right-[5%] top-[96%] text-muted-foreground text-xs text-right hidden sm:block">
              + Jira, Slack, more...
            </div>
          </div>
        </div>
      </section>

      {/* Windows XP Demo */}
      <section className="border-b">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8 py-8 text-center">
          <h2 className="text-2xl font-bold sm:text-3xl">App Demo</h2>
          <p className="mt-2 text-sm text-muted-foreground">UI preview only, no live functionality</p>
        </div>
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8 pb-8">
          <iframe
            src="/winxp/index.html"
            className="w-full bg-[#235cdc] rounded-xl overflow-hidden"
            style={{ height: '700px' }}
            title="LocalRouter Windows XP Demo"
            loading="lazy"
          />
          <p className="mt-2 text-[11px] text-muted-foreground/60 text-right">
            Desktop powered by <a href="https://github.com/ShizukuIchi/winXP" target="_blank" rel="noopener noreferrer" className="underline hover:text-muted-foreground">WinXP</a> theme
          </p>
        </div>
      </section>

      {/* Feature: Via Gateway or Proxy */}
      <section className="border-b py-16 sm:py-24">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            {/* Text */}
            <div>
              <div className="flex items-center gap-2 mb-4">
                <Network className="h-5 w-5 text-blue-500" />
                <span className="text-sm font-medium text-blue-500 uppercase tracking-wide">Three ways to connect</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Via Gateway or Proxy
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Connect clients via the <span className="font-medium text-foreground">Gateway</span> — an explicit OpenAI-compatible endpoint that routes every request across your providers — through the <span className="font-medium text-foreground">HTTPS Proxy</span>, a transparent pass-through that leaves tools like Claude Code and Codex on their own provider and subscription — or with the <span className="font-medium text-foreground">Reverse Proxy</span>, which wraps a local provider on its own port so apps you have already configured need no changes at all.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Server className="h-5 w-5 shrink-0 text-blue-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Via Gateway</span>
                    <p className="text-sm text-muted-foreground">A drop-in <code className="text-xs bg-muted px-1 py-0.5 rounded">/v1</code> API — one base URL and key, routed to 19+ providers, plus typed System One decisions on <code className="text-xs bg-muted px-1 py-0.5 rounded">/v1/systemone</code></p>
                    <code className="mt-1.5 block w-fit rounded bg-muted px-2 py-1 font-mono text-xs text-muted-foreground"><span className="text-blue-500">ANTHROPIC_BASE_URL</span>=http://localhost:3625 <span className="text-foreground font-semibold">claude</span></code>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Globe className="h-5 w-5 shrink-0 text-amber-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Via HTTPS Proxy</span>
                    <p className="text-sm text-muted-foreground">The tool keeps its own subscription and provider — every request shows up in the Monitor with tokens and cost, forwarded unchanged</p>
                    <code className="mt-1.5 block w-fit rounded bg-muted px-2 py-1 font-mono text-xs text-muted-foreground"><span className="text-amber-500">HTTPS_PROXY</span>=http://localhost:3626 <span className="text-foreground font-semibold">claude</span></code>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Repeat className="h-5 w-5 shrink-0 text-emerald-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Via Reverse Proxy</span>
                    <p className="text-sm text-muted-foreground">Wrap a local provider: Ollama is restarted on a new port and LocalRouter takes over the original one. Every app already pointing there keeps working untouched — and every call becomes visible</p>
                    <code className="mt-1.5 block w-fit rounded bg-muted px-2 py-1 font-mono text-xs text-muted-foreground"><span className="text-emerald-500">ANTHROPIC_BASE_URL</span>=http://localhost:11434 <span className="text-foreground font-semibold">claude</span></code>
                    <p className="mt-1.5 text-xs text-muted-foreground/70">Same address as before — nothing in the app changes</p>
                  </div>
                </li>
              </ul>
            </div>

            {/* Visual: two lanes through one hub */}
            <div className="relative overflow-x-auto">
              <div className="rounded-xl border-2 border-slate-700 bg-gradient-to-br from-slate-900 to-slate-950 p-4 shadow-2xl min-w-[420px]">
                <svg viewBox="0 0 560 322" className="w-full" role="img" aria-label="One app connects to LocalRouter three ways: through the Gateway, routed to many providers; through the HTTPS Proxy, passed through to its own provider; or through the Reverse Proxy, which holds a local provider's original port 11434 while Ollama itself is moved to port 11435">
                  {/* One app, three alternative paths */}
                  <rect x="24" y="136" width="152" height="54" rx="10" fill="rgba(255,255,255,0.04)" stroke="#475569" strokeWidth="1.5" />
                  <text x="100" y="159" textAnchor="middle" fill="#f8fafc" fontSize="12" fontWeight="500">Claude Code · Codex</text>
                  <text x="100" y="175" textAnchor="middle" fill="#64748b" fontSize="10">or any app you already use</text>

                  {/* app → gateway / proxy / reverse proxy */}
                  <path d="M176,150 C214,145 212,75 233,75" fill="none" stroke="#3b82f6" strokeWidth="2" strokeLinecap="round" />
                  <path d="M176,163 C206,163 210,166 233,166" fill="none" stroke="#f59e0b" strokeWidth="2" strokeLinecap="round" />
                  <path d="M176,177 C214,182 212,251 233,251" fill="none" stroke="#10b981" strokeWidth="2" strokeLinecap="round" />

                  {/* LocalRouter hub with the three options, divided */}
                  <rect x="235" y="26" width="90" height="262" rx="14" fill="#1e293b" stroke="#475569" strokeWidth="1.5" />
                  <text x="280" y="46" textAnchor="middle" fill="#e2e8f0" fontSize="11" fontWeight="600" letterSpacing="0.5">LocalRouter</text>

                  {/* Option 1: Gateway */}
                  <text x="280" y="66" textAnchor="middle" fill="#60a5fa" fontSize="9" fontWeight="700" letterSpacing="1.5">GATEWAY</text>
                  <rect x="246" y="72" width="68" height="24" rx="12" fill="#172554" stroke="#3b82f6" strokeWidth="1.5" />
                  <text x="280" y="88" textAnchor="middle" fill="#93c5fd" fontSize="10" fontWeight="600">:3625</text>

                  {/* divider */}
                  <line x1="245" y1="118" x2="315" y2="118" stroke="#475569" strokeWidth="1" strokeDasharray="4 4" />
                  <rect x="268" y="109" width="24" height="18" rx="9" fill="#1e293b" />
                  <text x="280" y="122" textAnchor="middle" fill="#64748b" fontSize="9" fontWeight="600">or</text>

                  {/* Option 2: HTTPS Proxy */}
                  <text x="280" y="146" textAnchor="middle" fill="#fbbf24" fontSize="9" fontWeight="700" letterSpacing="1.5">HTTPS PROXY</text>
                  <rect x="246" y="152" width="68" height="24" rx="12" fill="#451a03" stroke="#f59e0b" strokeWidth="1.5" />
                  <text x="280" y="168" textAnchor="middle" fill="#fcd34d" fontSize="10" fontWeight="600">:3626</text>

                  {/* divider */}
                  <line x1="245" y1="198" x2="315" y2="198" stroke="#475569" strokeWidth="1" strokeDasharray="4 4" />
                  <rect x="268" y="189" width="24" height="18" rx="9" fill="#1e293b" />
                  <text x="280" y="202" textAnchor="middle" fill="#64748b" fontSize="9" fontWeight="600">or</text>

                  {/* Option 3: Reverse Proxy — holds the provider's original port */}
                  <text x="280" y="226" textAnchor="middle" fill="#34d399" fontSize="9" fontWeight="700" letterSpacing="1.5">REVERSE PROXY</text>
                  <rect x="246" y="232" width="68" height="24" rx="12" fill="#022c22" stroke="#10b981" strokeWidth="1.5" />
                  <text x="280" y="248" textAnchor="middle" fill="#6ee7b7" fontSize="10" fontWeight="600">:11434</text>
                  <text x="280" y="270" textAnchor="middle" fill="#475569" fontSize="8">Ollama&apos;s own port</text>

                  {/* Gateway: routed across providers (lane y=84) */}
                  <path d="M316,84 C370,84 390,46 443,46" fill="none" stroke="#3b82f6" strokeWidth="1.5" opacity="0.85" />
                  <line x1="316" y1="84" x2="443" y2="84" stroke="#3b82f6" strokeWidth="1.5" opacity="0.85" />
                  <path d="M316,84 C370,84 390,122 443,122" fill="none" stroke="#3b82f6" strokeWidth="1.5" opacity="0.85" />
                  <circle cx="443" cy="46" r="3" fill="#3b82f6" />
                  <circle cx="443" cy="84" r="3" fill="#3b82f6" />
                  <circle cx="443" cy="122" r="3" fill="#3b82f6" />
                  <text x="453" y="50" fill="#94a3b8" fontSize="11">Anthropic</text>
                  <text x="453" y="88" fill="#94a3b8" fontSize="11">OpenAI</text>
                  <text x="453" y="126" fill="#94a3b8" fontSize="11">17+ more</text>
                  <text x="395" y="145" textAnchor="middle" fill="#475569" fontSize="9">routed to the best model</text>

                  {/* HTTPS Proxy: straight through to the app's own provider (lane y=164) */}
                  <line x1="316" y1="164" x2="443" y2="164" stroke="#f59e0b" strokeWidth="2" strokeLinecap="round" />
                  <circle cx="443" cy="164" r="3" fill="#f59e0b" />
                  <text x="453" y="160" fill="#94a3b8" fontSize="11">same provider,</text>
                  <text x="453" y="175" fill="#94a3b8" fontSize="11">same account</text>
                  <text x="330" y="190" fill="#475569" fontSize="9">observed · forwarded unchanged</text>

                  {/* Reverse Proxy: forwarded to the relocated Ollama (lane y=251) */}
                  <line x1="316" y1="251" x2="424" y2="251" stroke="#10b981" strokeWidth="2" strokeLinecap="round" />
                  <text x="370" y="244" textAnchor="middle" fill="#475569" fontSize="9">forwarded</text>

                  {/* Ollama, moved aside: original port struck out, new port live */}
                  <rect x="426" y="224" width="118" height="56" rx="10" fill="rgba(16,185,129,0.06)" stroke="#10b981" strokeWidth="1.5" />
                  <text x="485" y="243" textAnchor="middle" fill="#f8fafc" fontSize="12" fontWeight="500">Ollama</text>
                  {/* old port, crossed out */}
                  <text x="470" y="264" textAnchor="end" fill="#64748b" fontSize="10">:11434</text>
                  <line x1="438" y1="260" x2="472" y2="260" stroke="#f87171" strokeWidth="1.5" strokeLinecap="round" />
                  <text x="479" y="264" textAnchor="middle" fill="#64748b" fontSize="10">→</text>
                  {/* new port it was moved to */}
                  <text x="488" y="264" fill="#34d399" fontSize="10" fontWeight="600">:11435</text>
                  <text x="485" y="295" textAnchor="middle" fill="#475569" fontSize="9">restarted on a new port</text>
                  <text x="485" y="308" textAnchor="middle" fill="#475569" fontSize="9">apps keep using :11434</text>
                </svg>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Feature: Password managers */}
      <section className="border-b py-16 sm:py-24 bg-muted/30">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            {/* Visual: vault item → reference for the model → real value in the command */}
            <div className="relative order-2 lg:order-1">
              <div className="rounded-xl border-2 border-slate-700 bg-gradient-to-br from-emerald-950 to-slate-900 p-4 sm:p-6 shadow-2xl">
                <div className="grid grid-cols-3 sm:grid-cols-6 gap-3 mb-6">
                  {[
                    ['bitwarden.svg', 'Bitwarden'],
                    ['onepassword.svg', '1Password'],
                    ['keepassxc.svg', 'KeePass'],
                    ['lastpass.png', 'LastPass'],
                    ['protonpass.svg', 'Proton Pass'],
                    ['keeper.png', 'Keeper'],
                  ].map(([icon, name]) => (
                    <div key={name} className="flex flex-col items-center gap-1.5">
                      <div className="flex h-10 w-10 items-center justify-center rounded-lg bg-white">
                        <img src={`/icons/${icon}`} alt="" className="h-7 w-7 object-contain" />
                      </div>
                      <span className="text-[10px] text-slate-300 whitespace-nowrap">{name}</span>
                    </div>
                  ))}
                </div>

                {/* User message */}
                <div className="flex gap-3 mb-4">
                  <div className="h-7 w-7 rounded-full bg-blue-500/20 flex items-center justify-center shrink-0 mt-0.5">
                    <span className="text-blue-400 text-[10px] font-bold">U</span>
                  </div>
                  <div className="rounded-lg bg-blue-500/10 border border-blue-500/20 px-3 py-2">
                    <p className="text-white text-xs">Download a backup of my router&apos;s settings. The login is in Bitwarden.</p>
                  </div>
                </div>

                {/* What the model sees */}
                <div className="rounded-lg bg-slate-800/80 border border-slate-600 px-3 py-2">
                  <div className="flex items-center gap-2 mb-1.5">
                    <Eye className="h-3 w-3 text-orange-400" />
                    <span className="text-orange-400 text-[10px] font-medium">What the model sees</span>
                  </div>
                  <code className="block text-[10px] leading-relaxed text-slate-300 font-mono break-words">
                    username: admin<br />
                    password: <span className="text-orange-300">&lt;localrouter-redacted id=&apos;7f3a&apos;/&gt;</span>
                  </code>
                </div>
                <ArrowDown className="mx-auto my-2 h-4 w-4 text-slate-500" aria-hidden="true" />

                {/* What the model writes */}
                <div className="rounded-lg bg-slate-800/80 border border-slate-600 px-3 py-2">
                  <div className="flex items-center gap-2 mb-1.5">
                    <Terminal className="h-3 w-3 text-orange-400" />
                    <span className="text-orange-400 text-[10px] font-medium">What the model writes</span>
                  </div>
                  <code className="block text-[10px] leading-relaxed text-slate-300 font-mono break-words">
                    curl -u &quot;admin:<span className="text-orange-300">&lt;localrouter-redacted id=&apos;7f3a&apos;/&gt;</span>&quot; https://192.168.1.1/backup
                  </code>
                </div>
                <ArrowDown className="mx-auto my-2 h-4 w-4 text-slate-500" aria-hidden="true" />

                {/* What runs */}
                <div className="rounded-lg bg-emerald-500/10 border border-emerald-500/40 px-3 py-2">
                  <div className="flex items-center gap-2 mb-1.5">
                    <KeyRound className="h-3 w-3 text-emerald-400" />
                    <span className="text-emerald-400 text-[10px] font-medium">What runs on your computer</span>
                  </div>
                  <code className="block text-[10px] leading-relaxed text-slate-300 font-mono break-words">
                    curl -u &quot;admin:<span className="text-emerald-300">demo-only-password</span>&quot; https://192.168.1.1/backup
                  </code>
                </div>
              </div>
            </div>

            {/* Text */}
            <div className="order-1 lg:order-2">
              <div className="flex items-center gap-2 mb-4">
                <KeyRound className="h-5 w-5 text-emerald-500" />
                <span className="text-sm font-medium text-emerald-500 uppercase tracking-wide">Password Managers</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Your AI uses your passwords without seeing them
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Connect Bitwarden, 1Password, KeePass, LastPass, Proton Pass or Keeper. The model finds the login it needs and gets a reference instead of the password. LocalRouter puts in the real one where the reference is used.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-emerald-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Redacted from then on</span>
                    <p className="text-sm text-muted-foreground">Once a password was read, LocalRouter recognizes it in every later request and redacts it, also after a restart</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-emerald-500 mt-0.5" />
                  <div>
                    <span className="font-medium">You decide who may use it</span>
                    <p className="text-sm text-muted-foreground">Set every tool to Allow, Ask or Off for each client: search, read, one-time codes and, where supported, adding and deleting items</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-emerald-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Locks the way you want</span>
                    <p className="text-sm text-muted-foreground">After a while, when LocalRouter restarts, or never. Bitwarden opens with Touch ID or Windows Hello</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-emerald-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Official programs only</span>
                    <p className="text-sm text-muted-foreground">Vaults are opened through the official command line programs, such as <code className="text-xs bg-muted px-1 py-0.5 rounded">bw</code> and <code className="text-xs bg-muted px-1 py-0.5 rounded">op</code></p>
                  </div>
                </li>
              </ul>
              <Link to="/docs/password-managers" className="mt-6 inline-flex items-center gap-1 text-sm font-medium text-emerald-500 hover:text-emerald-400 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
            </div>
          </div>
        </div>
      </section>

      {/* Feature 1: Credential Management */}
      <section className="border-b py-16 sm:py-24">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            <div>
              <div className="flex items-center gap-2 mb-4">
                <Key className="h-5 w-5 text-blue-500" />
                <span className="text-sm font-medium text-blue-500 uppercase tracking-wide">Credential Management</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Centralized Credential Store
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Store provider API keys once. Issue per-client keys with scoped permissions. All secrets encrypted in OS keychain.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-blue-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Multiple auth methods</span>
                    <p className="text-sm text-muted-foreground">API key, OAuth, or STDIO-based authentication per client</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-blue-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Scoped access</span>
                    <p className="text-sm text-muted-foreground">Restrict each client to specific models, providers, and MCP servers</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-blue-500 mt-0.5" />
                  <div>
                    <span className="font-medium">OS keychain storage</span>
                    <p className="text-sm text-muted-foreground">Secrets encrypted via macOS Keychain, Windows Credential Manager, or libsecret</p>
                  </div>
                </li>
              </ul>
              <Link to="/docs/clients" className="mt-6 inline-flex items-center gap-1 text-sm font-medium text-blue-500 hover:text-blue-400 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
            </div>
            {/* Visual: Auth Flow Diagram */}
            <div className="relative overflow-x-auto">
              <div className="rounded-xl border-2 border-slate-700 bg-gradient-to-br from-slate-900 to-slate-800 p-6 shadow-2xl min-w-[480px]">
                {/* Five-column flow layout: Clients → Connector → LocalRouter → Connector → Providers */}
                <div className="flex items-stretch gap-2">
                  {/* Left: Clients */}
                  <div className="flex flex-col gap-2">
                    <div className="text-center mb-1">
                      <span className="text-blue-400 text-[10px] font-medium uppercase tracking-wide">Clients</span>
                    </div>
                    {/* Client 1 */}
                    <div className="flex items-center gap-2 px-2 py-1.5 rounded-lg bg-blue-500/10 border border-blue-500/30">
                      <img src="/icons/cursor.svg" alt="Cursor" className="h-4 w-4" />
                      <span className="text-white text-xs">Cursor</span>
                      <div className="ml-auto flex items-center gap-1">
                        <Key className="h-3 w-3 text-blue-400" />
                        <span className="text-blue-400 text-[10px] font-mono">key-1</span>
                      </div>
                    </div>
                    {/* Client 2 */}
                    <div className="flex items-center gap-2 px-2 py-1.5 rounded-lg bg-blue-500/10 border border-blue-500/30">
                      <div className="h-4 w-4 rounded bg-gradient-to-br from-cyan-500 to-blue-600 flex items-center justify-center text-white font-bold text-[8px]">C</div>
                      <span className="text-white text-xs">Cline</span>
                      <div className="ml-auto flex items-center gap-1">
                        <Key className="h-3 w-3 text-blue-400" />
                        <span className="text-blue-400 text-[10px] font-mono">key-2</span>
                      </div>
                    </div>
                    {/* Client 3 */}
                    <div className="flex items-center gap-2 px-2 py-1.5 rounded-lg bg-blue-500/10 border border-blue-500/30">
                      <img src="/icons/open-webui.png" alt="Open WebUI" className="h-4 w-4" />
                      <span className="text-white text-xs">WebUI</span>
                      <div className="ml-auto flex items-center gap-1">
                        <Key className="h-3 w-3 text-blue-400" />
                        <span className="text-blue-400 text-[10px] font-mono">key-3</span>
                      </div>
                    </div>
                  </div>

                  {/* Left Connector */}
                  <div className="flex flex-col items-center justify-center">
                    <div className="flex items-center gap-1">
                      <div className="w-4 h-0.5 bg-blue-500/50" />
                      <div className="px-1 py-0.5 rounded bg-blue-900/50 text-blue-400 text-[8px] font-mono">Auth</div>
                      <div className="w-4 h-0.5 bg-blue-500/50" />
                    </div>
                  </div>

                  {/* Center: LocalRouter Hub */}
                  <div className="flex flex-col items-center justify-center">
                    <div className="rounded-xl border-2 border-primary bg-gradient-to-br from-primary/20 to-violet-500/20 p-3 shadow-lg">
                      <div className="h-10 w-10 rounded-lg bg-gradient-to-br from-primary to-violet-600 flex items-center justify-center mx-auto mb-1">
                        <Shield className="h-5 w-5 text-white" />
                      </div>
                      <div className="text-white text-xs font-semibold text-center">LocalRouter</div>
                    </div>
                  </div>

                  {/* Right Connector */}
                  <div className="flex flex-col items-center justify-center">
                    <div className="flex items-center gap-1">
                      <div className="w-4 h-0.5 bg-violet-500/50" />
                      <div className="px-1 py-0.5 rounded bg-violet-900/50 text-violet-400 text-[8px] font-mono">API</div>
                      <div className="w-4 h-0.5 bg-violet-500/50" />
                    </div>
                  </div>

                  {/* Right: Providers */}
                  <div className="flex flex-col gap-2">
                    <div className="text-center mb-1">
                      <span className="text-violet-400 text-[10px] font-medium uppercase tracking-wide">Providers</span>
                    </div>
                    {/* Provider 1 */}
                    <div className="flex items-center gap-2 px-2 py-1.5 rounded-lg bg-violet-500/10 border border-violet-500/30">
                      <div className="flex items-center gap-1">
                        <Key className="h-3 w-3 text-violet-400" />
                        <span className="text-violet-400 text-[10px] font-mono">sk-...4f</span>
                      </div>
                      <img src="/icons/chatgpt.svg" alt="OpenAI" className="h-4 w-4 ml-auto" />
                      <span className="text-white text-xs">OpenAI</span>
                    </div>
                    {/* Provider 2 */}
                    <div className="flex items-center gap-2 px-2 py-1.5 rounded-lg bg-violet-500/10 border border-violet-500/30">
                      <div className="flex items-center gap-1">
                        <Key className="h-3 w-3 text-violet-400" />
                        <span className="text-violet-400 text-[10px] font-mono">sk-...8k</span>
                      </div>
                      <img src="/icons/anthropic.svg" alt="Anthropic" className="h-4 w-4 ml-auto" />
                      <span className="text-white text-xs">Anthropic</span>
                    </div>
                    {/* Provider 3 */}
                    <div className="flex items-center gap-2 px-2 py-1.5 rounded-lg bg-violet-500/10 border border-violet-500/30">
                      <div className="flex items-center gap-1">
                        <Key className="h-3 w-3 text-violet-400" />
                        <span className="text-violet-400 text-[10px] font-mono">gsk-...2n</span>
                      </div>
                      <div className="h-4 w-4 rounded bg-orange-500/30 flex items-center justify-center text-orange-400 text-[8px] font-bold ml-auto">G</div>
                      <span className="text-white text-xs">Groq</span>
                    </div>
                  </div>
                </div>

                {/* Bottom: System Keychain */}
                <div className="mt-5 pt-4 border-t border-slate-700">
                  <div className="flex items-center justify-center gap-3">
                    <div className="rounded-lg bg-amber-500/10 border border-amber-500/30 px-4 py-2 flex items-center gap-3">
                      <div className="h-8 w-8 rounded-lg bg-gradient-to-br from-amber-500 to-yellow-600 flex items-center justify-center">
                        <svg className="h-4 w-4 text-white" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                          <rect x="3" y="11" width="18" height="11" rx="2" ry="2" />
                          <path d="M7 11V7a5 5 0 0 1 10 0v4" />
                        </svg>
                      </div>
                      <div>
                        <div className="text-white text-xs font-medium">System Keychain</div>
                        <div className="text-amber-400 text-[10px]">All keys securely stored</div>
                      </div>
                      <div className="flex items-center gap-1.5 ml-2">
                        <div className="h-2 w-2 rounded-full bg-emerald-500 animate-pulse" />
                        <span className="text-emerald-400 text-[10px]">Encrypted</span>
                      </div>
                    </div>
                  </div>
                  {/* Key indicators */}
                  <div className="flex justify-center gap-8 mt-3">
                    <div className="flex items-center gap-1">
                      <Key className="h-3 w-3 text-blue-400" />
                      <span className="text-slate-500 text-[10px]">Client Keys</span>
                    </div>
                    <div className="flex items-center gap-1">
                      <Key className="h-3 w-3 text-violet-400" />
                      <span className="text-slate-500 text-[10px]">Provider Keys</span>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Feature 2: Auto Router */}
      <section className="border-b py-16 sm:py-24 bg-muted/30">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            {/* Visual: Decision Tree Flowchart */}
            <div className="relative order-2 lg:order-1">
              <div className="rounded-xl border bg-gradient-to-br from-violet-950 to-slate-900 p-6 shadow-2xl">
                {/* SVG Flowchart */}
                <svg viewBox="0 0 400 340" className="w-full h-auto" preserveAspectRatio="xMidYMid meet">
                  {/* Definitions */}
                  <defs>
                    <marker id="arrowhead" markerWidth="8" markerHeight="6" refX="8" refY="3" orient="auto">
                      <polygon points="0 0, 8 3, 0 6" fill="#8b5cf6" fillOpacity="0.7" />
                    </marker>
                    <marker id="arrowhead-amber" markerWidth="8" markerHeight="6" refX="8" refY="3" orient="auto">
                      <polygon points="0 0, 8 3, 0 6" fill="#f59e0b" fillOpacity="0.7" />
                    </marker>
                    <marker id="arrowhead-emerald" markerWidth="8" markerHeight="6" refX="8" refY="3" orient="auto">
                      <polygon points="0 0, 8 3, 0 6" fill="#10b981" fillOpacity="0.7" />
                    </marker>
                    <marker id="arrowhead-red" markerWidth="8" markerHeight="6" refX="8" refY="3" orient="auto">
                      <polygon points="0 0, 8 3, 0 6" fill="#ef4444" fillOpacity="0.7" />
                    </marker>
                    <marker id="arrowhead-slate" markerWidth="8" markerHeight="6" refX="8" refY="3" orient="auto">
                      <polygon points="0 0, 8 3, 0 6" fill="#64748b" fillOpacity="0.7" />
                    </marker>
                  </defs>

                  {/* Incoming Request */}
                  <rect x="140" y="8" width="120" height="28" rx="6" fill="rgba(255,255,255,0.1)" stroke="rgba(255,255,255,0.2)" />
                  <text x="200" y="26" textAnchor="middle" fill="white" fontSize="11" fontFamily="system-ui">
                    <tspan fill="#a78bfa">model:</tspan> &quot;auto&quot;
                  </text>

                  {/* Arrow to decision */}
                  <line x1="200" y1="36" x2="200" y2="54" stroke="#8b5cf6" strokeWidth="2" markerEnd="url(#arrowhead)" />

                  {/* Decision Diamond */}
                  <polygon points="200,58 260,88 200,118 140,88" fill="rgba(139,92,246,0.2)" stroke="rgba(139,92,246,0.5)" strokeWidth="2" />
                  <text x="200" y="85" textAnchor="middle" fill="#c4b5fd" fontSize="9" fontFamily="system-ui">Planning?</text>
                  <text x="200" y="97" textAnchor="middle" fill="#a78bfa" fontSize="8" fontFamily="system-ui">(Your policy)</text>

                  {/* Yes branch - to Strong */}
                  <line x1="140" y1="88" x2="80" y2="88" stroke="#10b981" strokeWidth="2" />
                  <line x1="80" y1="88" x2="80" y2="130" stroke="#10b981" strokeWidth="2" markerEnd="url(#arrowhead-emerald)" />
                  <text x="108" y="82" textAnchor="middle" fill="#10b981" fontSize="9" fontWeight="600">Yes</text>

                  {/* No branch - to Weak */}
                  <line x1="260" y1="88" x2="320" y2="88" stroke="#f59e0b" strokeWidth="2" />
                  <line x1="320" y1="88" x2="320" y2="130" stroke="#f59e0b" strokeWidth="2" markerEnd="url(#arrowhead-amber)" />
                  <text x="292" y="82" textAnchor="middle" fill="#f59e0b" fontSize="9" fontWeight="600">No</text>

                  {/* Strong Models Box */}
                  <rect x="20" y="134" width="120" height="32" rx="6" fill="rgba(16,185,129,0.15)" stroke="rgba(16,185,129,0.4)" strokeWidth="1.5" />
                  <text x="80" y="145" textAnchor="middle" fill="#34d399" fontSize="8" fontWeight="600" style={{ textTransform: 'uppercase' }}>PLANNING</text>
                  <text x="80" y="158" textAnchor="middle" fill="white" fontSize="10">Your planning model</text>

                  {/* Weak Models Box */}
                  <rect x="260" y="134" width="120" height="32" rx="6" fill="rgba(245,158,11,0.15)" stroke="rgba(245,158,11,0.4)" strokeWidth="1.5" />
                  <text x="320" y="145" textAnchor="middle" fill="#fbbf24" fontSize="8" fontWeight="600" style={{ textTransform: 'uppercase' }}>OTHER WORK</text>
                  <text x="320" y="158" textAnchor="middle" fill="white" fontSize="10">Your default model</text>

                  {/* Fallback arrows from policy routes to Secondary Provider */}
                  {/* Strong fail arrow */}
                  <line x1="80" y1="166" x2="80" y2="194" stroke="#ef4444" strokeWidth="1.5" strokeDasharray="4,2" markerEnd="url(#arrowhead-red)" />
                  <text x="92" y="185" fill="#f87171" fontSize="7">fail</text>

                  {/* Weak fail arrow */}
                  <line x1="320" y1="166" x2="320" y2="194" stroke="#ef4444" strokeWidth="1.5" strokeDasharray="4,2" markerEnd="url(#arrowhead-red)" />
                  <text x="332" y="185" fill="#f87171" fontSize="7">fail</text>

                  {/* Secondary Provider - Strong side */}
                  <rect x="20" y="198" width="120" height="32" rx="6" fill="rgba(59,130,246,0.15)" stroke="rgba(59,130,246,0.4)" strokeWidth="1.5" />
                  <text x="80" y="209" textAnchor="middle" fill="#60a5fa" fontSize="8" fontWeight="600" style={{ textTransform: 'uppercase' }}>FALLBACK PROVIDER</text>
                  <text x="80" y="222" textAnchor="middle" fill="white" fontSize="10">Anthropic / Gemini</text>

                  {/* Secondary Provider - Weak side */}
                  <rect x="260" y="198" width="120" height="32" rx="6" fill="rgba(59,130,246,0.15)" stroke="rgba(59,130,246,0.4)" strokeWidth="1.5" />
                  <text x="320" y="209" textAnchor="middle" fill="#60a5fa" fontSize="8" fontWeight="600" style={{ textTransform: 'uppercase' }}>FALLBACK PROVIDER</text>
                  <text x="320" y="222" textAnchor="middle" fill="white" fontSize="10">Anthropic / Groq</text>

                  {/* Fallback arrows to Offline */}
                  {/* Strong side to offline */}
                  <line x1="80" y1="230" x2="80" y2="258" stroke="#ef4444" strokeWidth="1.5" strokeDasharray="4,2" markerEnd="url(#arrowhead-red)" />
                  <text x="92" y="249" fill="#f87171" fontSize="7">fail</text>

                  {/* Weak side to offline */}
                  <line x1="320" y1="230" x2="320" y2="258" stroke="#ef4444" strokeWidth="1.5" strokeDasharray="4,2" markerEnd="url(#arrowhead-red)" />
                  <text x="332" y="249" fill="#f87171" fontSize="7">fail</text>

                  {/* Offline Models - Strong side */}
                  <rect x="20" y="262" width="120" height="32" rx="6" fill="rgba(100,116,139,0.2)" stroke="rgba(100,116,139,0.4)" strokeWidth="1.5" />
                  <text x="80" y="273" textAnchor="middle" fill="#94a3b8" fontSize="8" fontWeight="600" style={{ textTransform: 'uppercase' }}>OFFLINE FALLBACK</text>
                  <text x="80" y="286" textAnchor="middle" fill="white" fontSize="10">Llama 4 405B (local)</text>

                  {/* Offline Models - Weak side */}
                  <rect x="260" y="262" width="120" height="32" rx="6" fill="rgba(100,116,139,0.2)" stroke="rgba(100,116,139,0.4)" strokeWidth="1.5" />
                  <text x="320" y="273" textAnchor="middle" fill="#94a3b8" fontSize="8" fontWeight="600" style={{ textTransform: 'uppercase' }}>OFFLINE FALLBACK</text>
                  <text x="320" y="286" textAnchor="middle" fill="white" fontSize="10">Llama 3.2 3B (local)</text>

                  {/* Success checkmarks */}
                  <circle cx="150" cy="150" r="8" fill="rgba(16,185,129,0.3)" />
                  <text x="150" y="154" textAnchor="middle" fill="#10b981" fontSize="10">✓</text>

                  <circle cx="250" cy="150" r="8" fill="rgba(245,158,11,0.3)" />
                  <text x="250" y="154" textAnchor="middle" fill="#fbbf24" fontSize="10">✓</text>

                  <circle cx="150" cy="214" r="8" fill="rgba(59,130,246,0.3)" />
                  <text x="150" y="218" textAnchor="middle" fill="#60a5fa" fontSize="10">✓</text>

                  <circle cx="250" cy="214" r="8" fill="rgba(59,130,246,0.3)" />
                  <text x="250" y="218" textAnchor="middle" fill="#60a5fa" fontSize="10">✓</text>

                  <circle cx="150" cy="278" r="8" fill="rgba(100,116,139,0.3)" />
                  <text x="150" y="282" textAnchor="middle" fill="#94a3b8" fontSize="10">✓</text>

                  <circle cx="250" cy="278" r="8" fill="rgba(100,116,139,0.3)" />
                  <text x="250" y="282" textAnchor="middle" fill="#94a3b8" fontSize="10">✓</text>
                </svg>

                {/* Legend */}
                <div className="mt-4 pt-3 border-t border-white/10 flex flex-wrap justify-center gap-3">
                  <div className="flex items-center gap-1.5">
                    <div className="h-2 w-2 rounded-full bg-emerald-500" />
                    <span className="text-slate-400 text-[10px]">Planning Route</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <div className="h-2 w-2 rounded-full bg-amber-500" />
                    <span className="text-slate-400 text-[10px]">Default Route</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <div className="h-2 w-2 rounded-full bg-blue-500" />
                    <span className="text-slate-400 text-[10px]">Provider Fallback</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <div className="h-2 w-2 rounded-full bg-slate-500" />
                    <span className="text-slate-400 text-[10px]">Offline Fallback</span>
                  </div>
                </div>
              </div>
            </div>
            <div className="order-1 lg:order-2">
              <div className="flex items-center gap-2 mb-4">
                <Route className="h-5 w-5 text-violet-500" />
                <span className="text-sm font-medium text-violet-500 uppercase tracking-wide">Smart Routing</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Automatic Model Routing
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Request <code className="text-sm bg-muted px-1 rounded">model: &quot;auto&quot;</code> to apply your routing policy. Automatic failover on rate limits, outages, or policy errors.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-violet-500 mt-0.5" />
                  <div>
                    <span className="font-medium">User-defined routing policies</span>
                    <p className="text-sm text-muted-foreground">Choose a decision provider, write your question, and map each answer to a model. Explicit client mode rules run without inference.</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-violet-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Offline fallback</span>
                    <p className="text-sm text-muted-foreground">Falls back to local Ollama/LMStudio models when cloud providers are unreachable</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-violet-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Provider failover chain</span>
                    <p className="text-sm text-muted-foreground">Configure primary → secondary → offline provider sequence per route</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <FlaskConical className="h-5 w-5 shrink-0 text-amber-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Decision-model routing</span>
                    <p className="text-sm text-muted-foreground">Choose a decision model, define your question and map its answers to destination models</p>
                  </div>
                </li>
              </ul>
              <Link to="/docs/model-selection-routing" className="mt-6 inline-flex items-center gap-1 text-sm font-medium text-violet-500 hover:text-violet-400 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
            </div>
          </div>
        </div>
      </section>

      {/* MCP Platform */}
      <section className="border-b py-20 sm:py-32">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          {/* Hero: Unified MCP Gateway */}
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            <div>
              <div className="flex items-center gap-2 mb-4">
                <Wrench className="h-5 w-5 text-emerald-500" />
                <span className="text-sm font-medium text-emerald-500 uppercase tracking-wide">MCP Gateway</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Unified MCP Gateway
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Reverse proxy merging multiple MCP servers into one endpoint. Tools from all servers appear in a single namespace with client-level access control.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-emerald-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Unified tool namespace</span>
                    <p className="text-sm text-muted-foreground">All MCP server tools aggregated under one STDIO or SSE endpoint</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-emerald-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Client-level server restrictions</span>
                    <p className="text-sm text-muted-foreground">Whitelist specific MCP servers per client—others are hidden</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-emerald-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Context Management</span>
                    <p className="text-sm text-muted-foreground">98% catalog compression with FTS5 search—tools loaded on-demand via <code className="text-xs bg-muted px-1 rounded">ctx_search</code></p>
                  </div>
                </li>
              </ul>
              <Link to="/docs/unified-mcp-gateway" className="mt-6 inline-flex items-center gap-1 text-sm font-medium text-emerald-500 hover:text-emerald-400 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
            </div>
            {/* Visual: MCP via LLM Architecture */}
            <div className="relative overflow-hidden rounded-xl border bg-card shadow-2xl">
              <McpViaLlmDiagram />
            </div>
          </div>

          {/* Sub-features: Skills, Coding Agents, Marketplace */}
          <div className="mt-16 pt-16 border-t border-border/50">
            <div className="grid gap-8 md:grid-cols-2">
              {/* Skills via MCP */}
              <div className="group rounded-xl border bg-card p-6 hover:border-violet-500/50 transition-colors">
                <div className="flex items-center gap-2 mb-3">
                  <div className="h-8 w-8 rounded-lg bg-violet-500/10 flex items-center justify-center">
                    <Sparkles className="h-4 w-4 text-violet-500" />
                  </div>
                  <span className="text-sm font-medium text-violet-500 uppercase tracking-wide">Skills</span>
                </div>
                <h3 className="text-xl font-bold tracking-tight">Skills via MCP</h3>
                <p className="mt-2 text-sm text-muted-foreground">
                  Multi-step workflows exposed as callable MCP tools. Web search, code review, document summarization—each skill chains multiple operations behind a single tool call.
                </p>
                <ul className="mt-4 space-y-2">
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-violet-500 mt-0.5" />
                    <span><span className="font-medium">Composite workflows</span> — orchestrates API calls, file I/O, shell commands as atomic tools</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-violet-500 mt-0.5" />
                    <span><span className="font-medium">Per-client whitelist</span> — assign specific skills per client</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-violet-500 mt-0.5" />
                    <span><span className="font-medium">Standard MCP interface</span> — compatible with any MCP client</span>
                  </li>
                </ul>
                <Link to="/docs/skills" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-violet-500 hover:text-violet-400 transition-colors">
                  Learn more <span aria-hidden="true">&rarr;</span>
                </Link>
              </div>

              {/* AI Coding Agents via MCP */}
              <div className="group rounded-xl border bg-card p-6 hover:border-orange-500/50 transition-colors">
                <div className="flex items-center gap-2 mb-3">
                  <div className="h-8 w-8 rounded-lg bg-orange-500/10 flex items-center justify-center">
                    <Terminal className="h-4 w-4 text-orange-500" />
                  </div>
                  <span className="text-sm font-medium text-orange-500 uppercase tracking-wide">Coding Agents</span>
                </div>
                <h3 className="text-xl font-bold tracking-tight">AI Coding Agents via MCP</h3>
                <p className="mt-2 text-sm text-muted-foreground">
                  Orchestrate AI coding agents as MCP tools. Claude Code, Gemini CLI, Codex, and more — managed through unified MCP tools.
                </p>
                <ul className="mt-4 space-y-2">
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">10 agents</span> — Claude Code, Gemini CLI, Codex, Amp, Aider, and more</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">Session-based</span> — long-lived with bidirectional communication</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">Approval routing</span> — tool approvals forwarded via MCP elicitation</span>
                  </li>
                </ul>
                <Link to="/docs/coding-agents" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-orange-500 hover:text-orange-400 transition-colors">
                  Learn more <span aria-hidden="true">&rarr;</span>
                </Link>
              </div>

              {/* Marketplace for MCP & Skills */}
              <div className="group rounded-xl border bg-card p-6 hover:border-cyan-500/50 transition-colors">
                <div className="flex items-center gap-2 mb-3">
                  <div className="h-8 w-8 rounded-lg bg-cyan-500/10 flex items-center justify-center">
                    <Store className="h-4 w-4 text-cyan-500" />
                  </div>
                  <span className="text-sm font-medium text-cyan-500 uppercase tracking-wide">Marketplace</span>
                </div>
                <h3 className="text-xl font-bold tracking-tight">Marketplace for MCP &amp; Skills</h3>
                <p className="mt-2 text-sm text-muted-foreground">
                  Browse and install MCP servers and skills from registries. AI-assisted discovery via MCP tools. All installs require your approval.
                </p>
                <ul className="mt-4 space-y-2">
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-cyan-500 mt-0.5" />
                    <span><span className="font-medium">Multiple registries</span> — official, community, and private sources</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-cyan-500 mt-0.5" />
                    <span><span className="font-medium">MCP-exposed search</span> — AI agents query and suggest installations</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-cyan-500 mt-0.5" />
                    <span><span className="font-medium">Gated installation</span> — explicit approval required for every package</span>
                  </li>
                </ul>
                <Link to="/docs/marketplace" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-cyan-500 hover:text-cyan-400 transition-colors">
                  Learn more <span aria-hidden="true">&rarr;</span>
                </Link>
              </div>

              {/* MCP via LLM */}
              <div className="group rounded-xl border bg-card p-6 hover:border-orange-500/50 transition-colors">
                <div className="flex items-center gap-2 mb-3">
                  <div className="h-8 w-8 rounded-lg bg-orange-500/10 flex items-center justify-center">
                    <Route className="h-4 w-4 text-rose-500" />
                  </div>
                  <span className="text-sm font-medium text-orange-500 uppercase tracking-wide">MCP via LLM</span>
                </div>
                <h3 className="text-xl font-bold tracking-tight">MITM MCP Injection</h3>
                <p className="mt-2 text-sm text-muted-foreground">
                  Optionally inject MCP tools into LLM requests and execute tool calls server-side. Gives MCP capabilities to clients that don't natively support MCP — no client changes needed.
                </p>
                <ul className="mt-4 space-y-2">
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">Optional per-client</span> — enable for clients without MCP support, disable for those that have it</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">Agentic loop</span> — automatic tool call → execute → resume cycles</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">Mixed tools</span> — MCP tools run server-side, client tools returned normally</span>
                  </li>
                </ul>
                <Link to="/docs/mcp-via-llm" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-orange-500 hover:text-orange-400 transition-colors">
                  Learn more <span aria-hidden="true">&rarr;</span>
                </Link>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Push Relay */}
      <section className="border-b py-20 sm:py-32 bg-muted/30">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            {/* Visual: push types in → LocalRouter → push types out, with a held event */}
            <div className="relative order-2 lg:order-1 overflow-x-auto">
              <div className="rounded-xl border-2 border-slate-700 bg-gradient-to-br from-slate-900 to-slate-950 p-4 shadow-2xl">
                <svg viewBox="0 0 560 350" className="w-full" role="img" aria-label="Upstream MCP servers push events to LocalRouter as an MCP Events stream, MCP Events polling or a Claude Code Channel. LocalRouter delivers each event in the form each app understands: a Channel to Claude Code, a webhook to OpenClaw, and polling tools to Codex. An event set to Ask is held for approval with Deny, Edit and Allow.">
                  {/* Column labels */}
                  <text x="20" y="20" fill="#38bdf8" fontSize="9" fontWeight="700" letterSpacing="1.5">UPSTREAM SERVERS</text>
                  <text x="540" y="20" textAnchor="end" fill="#38bdf8" fontSize="9" fontWeight="700" letterSpacing="1.5">APPS</text>

                  {/* Upstream servers, each labelled with the push it offers */}
                  <rect x="20" y="30" width="150" height="48" rx="10" fill="rgba(255,255,255,0.04)" stroke="#475569" strokeWidth="1.5" />
                  <image href="/icons/vocalcord.svg" x="32" y="46" width="16" height="16" />
                  <text x="56" y="51" fill="#f8fafc" fontSize="12" fontWeight="500">VocalCord</text>
                  <text x="56" y="66" fill="#38bdf8" fontSize="10">Events stream</text>

                  <rect x="20" y="92" width="150" height="48" rx="10" fill="rgba(255,255,255,0.04)" stroke="#475569" strokeWidth="1.5" />
                  <Server x={32} y={108} width={16} height={16} color="#94a3b8" strokeWidth={2} />
                  <text x="56" y="113" fill="#f8fafc" fontSize="12" fontWeight="500">Any MCP server</text>
                  <text x="56" y="128" fill="#a78bfa" fontSize="10">Events poll</text>

                  <rect x="20" y="154" width="150" height="48" rx="10" fill="rgba(255,255,255,0.04)" stroke="#475569" strokeWidth="1.5" />
                  <image href="/icons/netget.svg" x="32" y="170" width="16" height="16" />
                  <text x="56" y="175" fill="#f8fafc" fontSize="12" fontWeight="500">NetGet</text>
                  <text x="56" y="190" fill="#fb923c" fontSize="10">Channel</text>

                  {/* servers → hub */}
                  <path d="M170,54 C206,54 202,84 235,84" fill="none" stroke="#38bdf8" strokeWidth="2" strokeLinecap="round" />
                  <line x1="170" y1="116" x2="235" y2="116" stroke="#a78bfa" strokeWidth="2" strokeLinecap="round" />
                  <path d="M170,178 C206,178 202,148 235,148" fill="none" stroke="#fb923c" strokeWidth="2" strokeLinecap="round" />

                  {/* LocalRouter hub */}
                  <rect x="235" y="30" width="90" height="172" rx="14" fill="#1e293b" stroke="#475569" strokeWidth="1.5" />
                  <text x="280" y="50" textAnchor="middle" fill="#e2e8f0" fontSize="11" fontWeight="600" letterSpacing="0.5">LocalRouter</text>
                  <rect x="245" y="62" width="70" height="22" rx="11" fill="#0f172a" stroke="#475569" strokeWidth="1.2" />
                  <text x="280" y="77" textAnchor="middle" fill="#cbd5e1" fontSize="9" fontWeight="600">one event</text>
                  <rect x="241" y="94" width="78" height="22" rx="11" fill="#451a03" stroke="#f59e0b" strokeWidth="1.2" />
                  <text x="280" y="108.5" textAnchor="middle" fill="#fcd34d" fontSize="7.5" fontWeight="600">Block · Ask · Allow</text>
                  <rect x="245" y="126" width="70" height="22" rx="11" fill="#0f172a" stroke="#475569" strokeWidth="1.2" />
                  <text x="280" y="141" textAnchor="middle" fill="#cbd5e1" fontSize="9" fontWeight="600">Monitor</text>
                  <rect x="245" y="158" width="70" height="22" rx="11" fill="#0f172a" stroke="#475569" strokeWidth="1.2" />
                  <text x="280" y="173" textAnchor="middle" fill="#cbd5e1" fontSize="9" fontWeight="600">translate</text>
                  <text x="280" y="195" textAnchor="middle" fill="#64748b" fontSize="8">same event id</text>

                  {/* hub → apps */}
                  <path d="M325,84 C358,84 354,54 390,54" fill="none" stroke="#fb923c" strokeWidth="2" strokeLinecap="round" />
                  <line x1="325" y1="116" x2="390" y2="116" stroke="#34d399" strokeWidth="2" strokeLinecap="round" />
                  <path d="M325,148 C358,148 354,178 390,178" fill="none" stroke="#60a5fa" strokeWidth="2" strokeLinecap="round" />

                  {/* Apps, each labelled with what it receives */}
                  <rect x="390" y="30" width="150" height="48" rx="10" fill="rgba(255,255,255,0.04)" stroke="#475569" strokeWidth="1.5" />
                  <image href="/icons/anthropic.svg" x="402" y="46" width="16" height="16" />
                  <text x="426" y="51" fill="#f8fafc" fontSize="12" fontWeight="500">Claude Code</text>
                  <text x="426" y="66" fill="#fb923c" fontSize="10">Channel</text>

                  <rect x="390" y="92" width="150" height="48" rx="10" fill="rgba(255,255,255,0.04)" stroke="#475569" strokeWidth="1.5" />
                  <image href="/icons/openclaw.png" x="402" y="108" width="16" height="16" />
                  <text x="426" y="113" fill="#f8fafc" fontSize="12" fontWeight="500">OpenClaw</text>
                  <text x="426" y="128" fill="#34d399" fontSize="10">Webhook</text>

                  <rect x="390" y="154" width="150" height="48" rx="10" fill="rgba(255,255,255,0.04)" stroke="#475569" strokeWidth="1.5" />
                  <image href="/icons/chatgpt.svg" x="402" y="170" width="16" height="16" />
                  <text x="426" y="175" fill="#f8fafc" fontSize="12" fontWeight="500">Codex</text>
                  <text x="426" y="190" fill="#60a5fa" fontSize="10">Polling tools</text>

                  {/* An event set to Ask waits for a decision */}
                  <line x1="280" y1="202" x2="280" y2="226" stroke="#f59e0b" strokeWidth="1.5" strokeDasharray="3 3" />
                  <text x="288" y="218" fill="#fbbf24" fontSize="9">held</text>
                  <foreignObject x="150" y="226" width="260" height="118">
                    <div className="dark h-full flex flex-col rounded-lg border-2 border-border bg-background p-2 text-foreground">
                      <div className="flex items-center gap-1.5">
                        <BellRing className="h-3.5 w-3.5 text-amber-500" />
                        <span className="text-[11px] font-bold leading-none">Push Event Approval</span>
                      </div>
                      <p className="mt-0.5 text-[9px] leading-tight text-muted-foreground">Held until you decide, before it reaches the app</p>
                      <div className="mt-1.5 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-[9px] leading-tight">
                        <span className="text-muted-foreground">Client:</span>
                        <span className="font-medium truncate">Claude Code</span>
                        <span className="text-muted-foreground">Event:</span>
                        <code className="font-mono truncate">vocalcord__message.received</code>
                      </div>
                      <div className="mt-auto flex gap-1.5">
                        <div className="flex h-6 flex-1 items-center justify-center rounded-md bg-destructive text-[10px] font-bold text-destructive-foreground">Deny</div>
                        <div className="flex h-6 items-center justify-center rounded-md bg-[#807000] px-2 text-[10px] font-bold text-white">
                          <Pencil className="mr-1 h-2.5 w-2.5" />
                          Edit
                        </div>
                        <div className="flex h-6 flex-1 items-center justify-center rounded-md bg-emerald-600 text-[10px] font-bold text-white">Allow</div>
                      </div>
                    </div>
                  </foreignObject>
                </svg>
              </div>
            </div>

            {/* Text */}
            <div className="order-1 lg:order-2">
              <div className="flex items-center gap-2 mb-4">
                <BellRing className="h-5 w-5 text-sky-500" />
                <span className="text-sm font-medium text-sky-500 uppercase tracking-wide">Push Relay</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Push Notifications, Translated
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                MCP servers can push events — new messages, finished jobs, alerts. LocalRouter receives every kind of push and delivers it in whatever form each app understands, so a server speaking MCP Events can wake Claude Code through Channels, and an app with no push support at all still gets it through polling tools.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <ArrowLeftRight className="h-5 w-5 shrink-0 text-sky-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Any push in, any push out</span>
                    <p className="text-sm text-muted-foreground">MCP Events (push, poll, and webhooks out to apps), Claude Code Channels and resource updates, translated between each other automatically</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Eye className="h-5 w-5 shrink-0 text-sky-500 mt-0.5" />
                  <div>
                    <span className="font-medium">See and control every event</span>
                    <p className="text-sm text-muted-foreground">Allow, Ask or Off per app, server and event type; inspect, hold or edit events in Monitor before they reach the app</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Blocks className="h-5 w-5 shrink-0 text-sky-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Works with every app</span>
                    <p className="text-sm text-muted-foreground">Native push where the app supports it, LocalRouter&apos;s polling tools where it doesn&apos;t</p>
                  </div>
                </li>
              </ul>
              <Link to="/docs/push-relay" className="mt-6 inline-flex items-center gap-1 text-sm font-medium text-sky-500 hover:text-sky-400 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
            </div>
          </div>
        </div>
      </section>

      <SecretPlaceholderDiagram />

      {/* Safety Platform */}
      <section className="border-b py-20 sm:py-32">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          {/* Hero: Runtime Safety Layer */}
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            <div>
              <div className="flex items-center gap-2 mb-4">
                <ShieldCheck className="h-5 w-5 text-amber-500" />
                <span className="text-sm font-medium text-amber-500 uppercase tracking-wide">Safety</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Runtime Safety
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Every request passes through LocalRouter's safety layer — content scanning, secret detection, approval gates, and MCP permission controls. Configurable per client, model, and server.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-amber-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Multi-layer protection</span>
                    <p className="text-sm text-muted-foreground">Content safety scanning, secret detection, and runtime approval gates all run in the request pipeline</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-amber-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Interactive approval popups</span>
                    <p className="text-sm text-muted-foreground">Inspect, modify, allow, or deny any operation in real time — from tool calls to LLM sampling requests</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-amber-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Per-client policies</span>
                    <p className="text-sm text-muted-foreground">Granular rules per client, model, MCP server, and skill — allow once, for session, or deny</p>
                  </div>
                </li>
              </ul>
              <Link to="/docs/firewall" className="mt-6 inline-flex items-center gap-1 text-sm font-medium text-amber-500 hover:text-amber-400 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
            </div>
            {/* Visual: Firewall Architecture */}
            <div className="relative">
              <div className="relative w-full aspect-[4/3]">
                {/* SVG Connection Lines */}
                <svg className="absolute inset-0 w-full h-full pointer-events-none" viewBox="0 0 400 300" preserveAspectRatio="xMidYMid meet">
                  {/* Left clients to firewall */}
                  <path d="M 88 66 Q 120 66 155 112" stroke="url(#fw-gradient-blue)" strokeWidth="2" fill="none" opacity="0.7" />
                  <path d="M 94 78 Q 125 78 155 117" stroke="url(#fw-gradient-blue)" strokeWidth="2" fill="none" opacity="0.7" />
                  <path d="M 100 90 Q 128 90 155 122" stroke="url(#fw-gradient-blue)" strokeWidth="2" fill="none" opacity="0.7" />

                  {/* Firewall to right resources */}
                  <path d="M 245 109 Q 274 66 302 66" stroke="url(#fw-gradient-multi)" strokeWidth="2" fill="none" opacity="0.7" />
                  <path d="M 245 114 Q 274 78 302 78" stroke="url(#fw-gradient-multi)" strokeWidth="2" fill="none" opacity="0.7" />
                  <path d="M 245 119 Q 270 90 296 90" stroke="url(#fw-gradient-multi)" strokeWidth="2" fill="none" opacity="0.7" />
                  <path d="M 245 124 Q 268 102 290 102" stroke="url(#fw-gradient-multi)" strokeWidth="2" fill="none" opacity="0.7" />

                  <defs>
                    <linearGradient id="fw-gradient-blue" x1="0%" y1="0%" x2="100%" y2="0%">
                      <stop offset="0%" stopColor="#3b82f6" stopOpacity="0.8" />
                      <stop offset="100%" stopColor="#f59e0b" stopOpacity="0.5" />
                    </linearGradient>
                    <linearGradient id="fw-gradient-multi" x1="0%" y1="0%" x2="100%" y2="0%">
                      <stop offset="0%" stopColor="#f59e0b" stopOpacity="0.5" />
                      <stop offset="100%" stopColor="#8b5cf6" stopOpacity="0.8" />
                    </linearGradient>
                  </defs>
                </svg>

                {/* Left: Clients Stack */}
                <div className="absolute left-[2%] top-[12%]">
                  <div className="text-[9px] sm:text-xs font-medium text-blue-500 uppercase tracking-wide mb-2">Clients</div>
                  <div className="relative">
                    <div className="absolute top-8 left-4 flex items-center gap-1.5 px-2 py-1.5 rounded-lg bg-blue-500/10 border border-blue-500/30 shadow-sm backdrop-blur-sm">
                      <img src="/icons/open-webui.png" alt="Open WebUI" className="h-4 w-4" />
                      <span className="text-[10px] sm:text-xs font-medium text-white/80">WebUI</span>
                    </div>
                    <div className="absolute top-4 left-2 flex items-center gap-1.5 px-2 py-1.5 rounded-lg bg-blue-500/15 border border-blue-500/40 shadow-sm backdrop-blur-sm">
                      <div className="h-4 w-4 rounded bg-gradient-to-br from-cyan-500 to-blue-600 flex items-center justify-center text-white font-bold text-[7px]">C</div>
                      <span className="text-[10px] sm:text-xs font-medium text-white/90">Cline</span>
                    </div>
                    <div className="relative flex items-center gap-1.5 px-2 py-1.5 rounded-lg bg-blue-500/20 border border-blue-500/50 shadow-lg backdrop-blur-sm">
                      <img src="/icons/cursor.svg" alt="Cursor" className="h-4 w-4" />
                      <span className="text-[10px] sm:text-xs font-medium text-white">Cursor</span>
                    </div>
                  </div>
                </div>

                {/* Center: LocalRouter Safety */}
                <div className="absolute left-1/2 top-[28%] -translate-x-1/2">
                  <div className="rounded-xl border-2 border-amber-500/50 bg-gradient-to-br from-amber-500/20 to-orange-500/20 p-3 shadow-xl backdrop-blur-sm">
                    <div className="text-center">
                      <div className="h-10 w-10 rounded-lg bg-gradient-to-br from-amber-500 to-orange-600 flex items-center justify-center mx-auto mb-1 shadow-lg">
                        <Shield className="h-5 w-5 text-white" />
                      </div>
                      <div className="font-bold text-xs text-white">LocalRouter</div>
                      <div className="text-[9px] text-amber-400">Safety Layer</div>
                    </div>
                  </div>
                </div>

                {/* Right: Resources Stack */}
                <div className="absolute right-[2%] top-[12%]">
                  <div className="text-[9px] sm:text-xs font-medium text-violet-500 uppercase tracking-wide mb-2 text-right">Resources</div>
                  <div className="relative">
                    <div className="absolute top-12 -left-4 flex items-center gap-1.5 px-2 py-1.5 rounded-lg bg-cyan-500/10 border border-cyan-500/30 shadow-sm backdrop-blur-sm">
                      <Store className="h-4 w-4 text-cyan-400" />
                      <span className="text-[10px] sm:text-xs font-medium text-white/80">Marketplace</span>
                    </div>
                    <div className="absolute top-8 -left-2 flex items-center gap-1.5 px-2 py-1.5 rounded-lg bg-violet-500/10 border border-violet-500/30 shadow-sm backdrop-blur-sm">
                      <Sparkles className="h-4 w-4 text-violet-400" />
                      <span className="text-[10px] sm:text-xs font-medium text-white/85">Skills</span>
                    </div>
                    <div className="absolute top-4 left-0 flex items-center gap-1.5 px-2 py-1.5 rounded-lg bg-emerald-500/15 border border-emerald-500/40 shadow-sm backdrop-blur-sm">
                      <Wrench className="h-4 w-4 text-emerald-400" />
                      <span className="text-[10px] sm:text-xs font-medium text-white/90">MCPs</span>
                    </div>
                    <div className="relative flex items-center gap-1.5 px-2 py-1.5 rounded-lg bg-violet-500/20 border border-violet-500/50 shadow-lg backdrop-blur-sm">
                      <img src="/icons/chatgpt.svg" alt="LLM" className="h-4 w-4" />
                      <span className="text-[10px] sm:text-xs font-medium text-white">LLMs</span>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          </div>

          {/* Sub-features: GuardRails, Secret Scanning, Approvals, Elicitation & Sampling */}
          <div className="mt-16 pt-16 border-t border-border/50">
            <div className="grid gap-8 md:grid-cols-2">
              {/* Content Safety (GuardRails) */}
              <div className="relative overflow-visible mt-0 lg:mt-28">
                <div className="relative group rounded-xl border bg-card/95 backdrop-blur-sm p-6 hover:border-red-500/50 transition-colors overflow-visible">
                  <div className="flex items-center gap-2 mb-3">
                    <div className="h-8 w-8 rounded-lg bg-red-500/10 flex items-center justify-center">
                      <Shield className="h-4 w-4 text-red-500" />
                    </div>
                    <span className="text-sm font-medium text-red-500 uppercase tracking-wide">GuardRails</span>
                  </div>
                  <div className="relative">
                    <h3 className="text-xl font-bold tracking-tight">Content Safety Inspection</h3>
                    <div className="hidden lg:block absolute bottom-0 -right-1 pointer-events-none z-10">
                      <div className="scale-[0.5] origin-bottom-right">
                        <GuardrailApprovalDemo />
                      </div>
                    </div>
                  </div>
                  <p className="mt-2 text-sm text-muted-foreground">
                    Scan LLM requests and responses for prompt injection, jailbreaks, PII leakage, and code injection. When a rule triggers, a popup lets you allow or deny.
                  </p>
                  <ul className="mt-4 space-y-2">
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-red-500 mt-0.5" />
                      <span><span className="font-medium">Multi-source detection</span> — built-in rules, Microsoft Presidio, LLM Guard</span>
                    </li>
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-red-500 mt-0.5" />
                      <span><span className="font-medium">Moderation API</span> — OpenAI-compatible <code className="text-xs bg-muted px-1 rounded">/v1/moderations</code> endpoint</span>
                    </li>
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-red-500 mt-0.5" />
                      <span><span className="font-medium">Parallel scanning</span> — zero-latency overhead on clean requests</span>
                    </li>
                  </ul>
                  <Link to="/docs/guardrails" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-red-500 hover:text-red-400 transition-colors">
                    Learn more <span aria-hidden="true">&rarr;</span>
                  </Link>
                </div>
              </div>

              {/* Secret Scanning */}
              <div className="relative overflow-visible mt-0 lg:mt-28">
                <div className="relative group rounded-xl border bg-card/95 backdrop-blur-sm p-6 hover:border-orange-500/50 transition-colors overflow-visible">
                  <div className="flex items-center gap-2 mb-3">
                    <div className="h-8 w-8 rounded-lg bg-orange-500/10 flex items-center justify-center">
                      <KeyRound className="h-4 w-4 text-orange-500" />
                    </div>
                    <span className="text-sm font-medium text-orange-500 uppercase tracking-wide">Secret Scanning</span>
                  </div>
                  <div className="relative">
                    <h3 className="text-xl font-bold tracking-tight">Secret Scanning</h3>
                    <div className="hidden lg:block absolute bottom-0 -right-1 pointer-events-none z-10">
                      <div className="scale-[0.5] origin-bottom-right">
                        <SecretScanApprovalDemo />
                      </div>
                    </div>
                  </div>
                  <p className="mt-2 text-sm text-muted-foreground">
                    Scans outbound requests for API keys, tokens, and passwords before they reach providers. Multi-stage pipeline with regex matching and Shannon entropy filtering.
                  </p>
                  <ul className="mt-4 space-y-2">
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                      <span><span className="font-medium">Regex + Shannon entropy</span> — multi-stage pipeline catches real secrets, ignores false positives</span>
                    </li>
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                      <span><span className="font-medium">Three actions</span> — Ask (popup), Notify (alert), Off — per-client override</span>
                    </li>
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                      <span><span className="font-medium">Time-based bypass</span> — approve once for a configurable period</span>
                    </li>
                  </ul>
                  <Link to="/docs/secret-scanning" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-orange-500 hover:text-orange-400 transition-colors">
                    Learn more <span aria-hidden="true">&rarr;</span>
                  </Link>
                </div>
              </div>

              {/* Runtime Approvals */}
              <div className="relative overflow-visible mt-0 lg:mt-28">
                <div className="relative group rounded-xl border bg-card/95 backdrop-blur-sm p-6 hover:border-amber-500/50 transition-colors overflow-visible">
                  <div className="flex items-center gap-2 mb-3">
                    <div className="h-8 w-8 rounded-lg bg-amber-500/10 flex items-center justify-center">
                      <ShieldCheck className="h-4 w-4 text-amber-500" />
                    </div>
                    <span className="text-sm font-medium text-amber-500 uppercase tracking-wide">Firewall</span>
                  </div>
                  <div className="relative">
                    <h3 className="text-xl font-bold tracking-tight">Runtime Approval Firewall</h3>
                    <div className="hidden lg:block absolute bottom-0 -right-1 pointer-events-none z-10">
                      <div className="scale-[0.5] origin-bottom-right">
                        <FirewallApprovalDemo />
                      </div>
                    </div>
                  </div>
                  <p className="mt-2 text-sm text-muted-foreground">
                    Interactive approval prompts for sensitive operations. Inspect and modify tool arguments, model parameters, and API payloads in real time.
                  </p>
                  <ul className="mt-4 space-y-2">
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-amber-500 mt-0.5" />
                      <span><span className="font-medium">Request inspection & modification</span> — edit tool args, model params before they reach their destination</span>
                    </li>
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-amber-500 mt-0.5" />
                      <span><span className="font-medium">Granular policies</span> — per-client, per-model, per-MCP server, per-skill</span>
                    </li>
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-amber-500 mt-0.5" />
                      <span><span className="font-medium">Allow once / for session / deny</span> — configurable per client</span>
                    </li>
                  </ul>
                  <Link to="/docs/firewall" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-amber-500 hover:text-amber-400 transition-colors">
                    Learn more <span aria-hidden="true">&rarr;</span>
                  </Link>
                </div>
              </div>

              {/* Elicitation & Sampling */}
              <div className="relative overflow-visible mt-0 lg:mt-28">
                <div className="relative group rounded-xl border bg-card/95 backdrop-blur-sm p-6 hover:border-indigo-500/50 transition-colors overflow-visible">
                  <div className="flex items-center gap-2 mb-3">
                    <div className="h-8 w-8 rounded-lg bg-indigo-500/10 flex items-center justify-center">
                      <MessagesSquare className="h-4 w-4 text-indigo-500" />
                    </div>
                    <span className="text-sm font-medium text-indigo-500 uppercase tracking-wide">MCP Permissions</span>
                  </div>
                  <div className="relative">
                    <h3 className="text-xl font-bold tracking-tight">Elicitation &amp; Sampling</h3>
                    <div className="hidden lg:block absolute bottom-0 -right-1 pointer-events-none z-10">
                      <div className="scale-[0.5] origin-bottom-right">
                        <ElicitationDemo />
                      </div>
                    </div>
                  </div>
                  <p className="mt-2 text-sm text-muted-foreground">
                    MCP servers can request user input via structured forms and route LLM completions through your configured providers — all gated by approval policies.
                  </p>
                  <ul className="mt-4 space-y-2">
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-indigo-500 mt-0.5" />
                      <span><span className="font-medium">Elicitation</span> — servers request structured user input via JSON Schema popup forms</span>
                    </li>
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-indigo-500 mt-0.5" />
                      <span><span className="font-medium">Sampling</span> — servers request LLM completions routed through your providers</span>
                    </li>
                    <li className="flex gap-2 text-sm">
                      <Check className="h-4 w-4 shrink-0 text-indigo-500 mt-0.5" />
                      <span><span className="font-medium">Gated access</span> — Allow / Ask / Deny policies per server</span>
                    </li>
                  </ul>
                  <Link to="/docs/unified-mcp-gateway" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-indigo-500 hover:text-indigo-400 transition-colors">
                    Learn more <span aria-hidden="true">&rarr;</span>
                  </Link>
                </div>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Optimizations */}
      <section className="border-b py-20 sm:py-32 bg-muted/30">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          {/* Hero: Built-in Optimizations */}
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            <div>
              <div className="flex items-center gap-2 mb-4">
                <Zap className="h-5 w-5 text-teal-500" />
                <span className="text-sm font-medium text-teal-500 uppercase tracking-wide">Optimizations</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Built-in Optimizations
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Automatic repairs, intelligent compression, and token optimization — all running transparently in the request pipeline with zero configuration required.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-teal-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Pipeline stages run in parallel</span>
                    <p className="text-sm text-muted-foreground">JSON repair, catalog compression, output indexing, and history compression execute concurrently — no added latency</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-teal-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Zero-config defaults</span>
                    <p className="text-sm text-muted-foreground">Works out of the box with sensible defaults — per-client overrides available for every stage</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-teal-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Transparent to clients</span>
                    <p className="text-sm text-muted-foreground">All optimizations happen between your app and the provider — no client-side changes needed</p>
                  </div>
                </li>
              </ul>
            </div>
            {/* Visual: Optimization Pipeline */}
            <div className="relative overflow-x-auto">
              <div className="rounded-xl border-2 border-slate-700 bg-gradient-to-br from-teal-950 to-slate-900 p-6 shadow-2xl min-w-[480px]">
                {/* Three nodes: Client → LocalRouter → LLM */}
                <div className="flex items-start gap-3">
                  {/* Client */}
                  <div className="flex flex-col items-center w-20 shrink-0">
                    <div className="rounded-lg bg-blue-500/20 border border-blue-500/30 p-2.5 text-center w-full">
                      <div className="h-7 w-7 rounded bg-blue-500/30 flex items-center justify-center mx-auto mb-1">
                        <span className="text-blue-400 text-xs font-bold">{'</>'}</span>
                      </div>
                      <div className="text-white text-[10px] font-medium">Client</div>
                    </div>
                  </div>

                  {/* Request flow (top) + Response flow (bottom) */}
                  <div className="flex-1 flex flex-col gap-3 pt-1">
                    {/* Request → */}
                    <div>
                      <div className="flex items-center gap-1 mb-1.5">
                        <div className="flex-1 h-px bg-slate-600" />
                        <ArrowRight className="h-3 w-3 text-slate-500" />
                      </div>
                      <div className="space-y-1">
                        <div className="flex items-center gap-1.5 rounded bg-orange-500/10 border border-orange-500/20 px-2 py-1">
                          <Minimize2 className="h-3 w-3 text-orange-400 shrink-0" />
                          <span className="text-[10px] text-orange-400 font-medium">Compressed Chat History</span>
                        </div>
                        <div className="flex items-center gap-1.5 rounded bg-teal-500/10 border border-teal-500/20 px-2 py-1">
                          <Database className="h-3 w-3 text-teal-400 shrink-0" />
                          <span className="text-[10px] text-teal-400 font-medium">Deferred Loading</span>
                        </div>
                      </div>
                    </div>
                    {/* ← Response */}
                    <div>
                      <div className="flex items-center gap-1 mb-1.5">
                        <ArrowRight className="h-3 w-3 text-slate-500 rotate-180" />
                        <div className="flex-1 h-px bg-slate-600" />
                      </div>
                      <div className="space-y-1">
                        <div className="flex items-center gap-1.5 rounded bg-blue-500/10 border border-blue-500/20 px-2 py-1">
                          <Wrench className="h-3 w-3 text-blue-400 shrink-0" />
                          <span className="text-[10px] text-blue-400 font-medium">Response Healing</span>
                        </div>
                        <div className="flex items-center gap-1.5 rounded bg-sky-500/10 border border-sky-500/20 px-2 py-1">
                          <Search className="h-3 w-3 text-sky-400 shrink-0" />
                          <span className="text-[10px] text-sky-400 font-medium">Indexed Tool Output</span>
                        </div>
                      </div>
                    </div>
                  </div>

                  {/* LocalRouter */}
                  <div className="flex flex-col items-center w-24 shrink-0">
                    <div className="rounded-lg bg-teal-500/20 border-2 border-teal-500/50 p-2.5 text-center w-full">
                      <Zap className="h-5 w-5 text-teal-400 mx-auto mb-1" />
                      <div className="text-white text-[10px] font-medium">LocalRouter</div>
                      <div className="text-teal-400 text-[9px]">MCP Gateway</div>
                    </div>
                  </div>

                  {/* Request/Response to LLM */}
                  <div className="flex-1 flex flex-col gap-3 pt-1">
                    {/* Request → */}
                    <div>
                      <div className="flex items-center gap-1 mb-1.5">
                        <div className="flex-1 h-px bg-slate-600" />
                        <ArrowRight className="h-3 w-3 text-slate-500" />
                      </div>
                      <div className="space-y-1">
                        <div className="rounded bg-white/5 border border-white/10 px-2 py-1">
                          <span className="text-slate-400 text-[10px]">Optimized request</span>
                        </div>
                      </div>
                    </div>
                    {/* ← Response */}
                    <div>
                      <div className="flex items-center gap-1 mb-1.5">
                        <ArrowRight className="h-3 w-3 text-slate-500 rotate-180" />
                        <div className="flex-1 h-px bg-slate-600" />
                      </div>
                      <div className="space-y-1">
                        <div className="rounded bg-white/5 border border-white/10 px-2 py-1">
                          <span className="text-slate-400 text-[10px]">Raw response</span>
                        </div>
                      </div>
                    </div>
                  </div>

                  {/* LLM Provider */}
                  <div className="flex flex-col items-center w-20 shrink-0">
                    <div className="rounded-lg bg-emerald-500/20 border border-emerald-500/30 p-2.5 text-center w-full">
                      <div className="h-7 w-7 rounded bg-emerald-500/30 flex items-center justify-center mx-auto mb-1">
                        <Zap className="h-3.5 w-3.5 text-emerald-400" />
                      </div>
                      <div className="text-white text-[10px] font-medium">LLM</div>
                    </div>
                  </div>
                </div>

                {/* Legend */}
                <div className="mt-5 pt-3 border-t border-white/10 grid grid-cols-2 gap-x-4 gap-y-1.5">
                  <div className="flex items-center gap-1.5">
                    <Minimize2 className="h-2.5 w-2.5 text-orange-400" />
                    <span className="text-slate-400 text-[10px]">Compresses past messages in history</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Wrench className="h-2.5 w-2.5 text-blue-400" />
                    <span className="text-slate-400 text-[10px]">Fixes malformed JSON responses</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Database className="h-2.5 w-2.5 text-teal-400" />
                    <span className="text-slate-400 text-[10px]">Defers MCP tools, loads on-demand</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Search className="h-2.5 w-2.5 text-sky-400" />
                    <span className="text-slate-400 text-[10px]">Indexes file reads, scripts, web fetch</span>
                  </div>
                </div>
              </div>
            </div>
          </div>

          {/* Sub-features */}
          <div className="mt-16 pt-16 border-t border-border/50">
            <div className="grid gap-8 md:grid-cols-2">
              {/* Deferred Loading */}
              <div className="group rounded-xl border bg-card p-6 hover:border-teal-500/50 transition-colors">
                <div className="flex items-center gap-2 mb-3">
                  <div className="h-8 w-8 rounded-lg bg-teal-500/10 flex items-center justify-center">
                    <Database className="h-4 w-4 text-teal-500" />
                  </div>
                  <span className="text-sm font-medium text-teal-500 uppercase tracking-wide">Context Management</span>
                </div>
                <h3 className="text-xl font-bold tracking-tight">Deferred Loading</h3>
                <p className="mt-2 text-sm text-muted-foreground">
                  Progressive compression shrinks MCP tool catalogs to fit any context window. FTS5 search index lets AI discover and activate tools on-demand.
                </p>
                <ul className="mt-4 space-y-2">
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-teal-500 mt-0.5" />
                    <span><span className="font-medium">3-phase compression</span> — descriptions, servers, then counts</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-teal-500 mt-0.5" />
                    <span><span className="font-medium">Search activation</span> — <code className="text-xs bg-muted px-1 rounded">ctx_search</code> discovers deferred tools</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-teal-500 mt-0.5" />
                    <span><span className="font-medium">Auto-tuned</span> — thresholds adapt to your context window</span>
                  </li>
                </ul>
                <Link to="/docs/context-management" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-teal-500 hover:text-teal-400 transition-colors">
                  Learn more <span aria-hidden="true">&rarr;</span>
                </Link>
              </div>

              {/* Automatic Response Healing */}
              <div className="group rounded-xl border bg-card p-6 hover:border-blue-500/50 transition-colors">
                <div className="flex items-center gap-2 mb-3">
                  <div className="h-8 w-8 rounded-lg bg-blue-500/10 flex items-center justify-center">
                    <Wrench className="h-4 w-4 text-blue-500" />
                  </div>
                  <span className="text-sm font-medium text-blue-500 uppercase tracking-wide">JSON Repair</span>
                </div>
                <h3 className="text-xl font-bold tracking-tight">Automatic Response Healing</h3>
                <p className="mt-2 text-sm text-muted-foreground">
                  LLMs return malformed JSON — trailing commas, missing brackets, wrong types. LocalRouter fixes it automatically before it reaches your app, including during streaming.
                </p>
                <ul className="mt-4 space-y-2">
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-blue-500 mt-0.5" />
                    <span><span className="font-medium">Syntax repair</span> — fixes commas, brackets, quotes, fences, and prose wrapping</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-blue-500 mt-0.5" />
                    <span><span className="font-medium">Schema coercion</span> — coerces types, normalizes enums, strips extra fields</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-blue-500 mt-0.5" />
                    <span><span className="font-medium">Streaming</span> — character-at-a-time state machine, no buffering</span>
                  </li>
                </ul>
                <Link to="/research/json-healing" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-blue-500 hover:text-blue-400 transition-colors">
                  Learn more <span aria-hidden="true">&rarr;</span>
                </Link>
              </div>

              {/* Indexed Tool Output */}
              <div className="group rounded-xl border bg-card p-6 hover:border-sky-500/50 transition-colors">
                <div className="flex items-center gap-2 mb-3">
                  <div className="h-8 w-8 rounded-lg bg-sky-500/10 flex items-center justify-center">
                    <Search className="h-4 w-4 text-sky-500" />
                  </div>
                  <span className="text-sm font-medium text-sky-500 uppercase tracking-wide">Context Mode</span>
                </div>
                <h3 className="text-xl font-bold tracking-tight">Indexed Tool Output</h3>
                <p className="mt-2 text-sm text-muted-foreground">
                  Large outputs from Bash, WebFetch, and MCP tools are automatically indexed into a searchable FTS5 store. AI retrieves relevant fragments on demand instead of flooding context.
                </p>
                <ul className="mt-4 space-y-2">
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-sky-500 mt-0.5" />
                    <span><span className="font-medium">Auto-indexing</span> — tool outputs above threshold are indexed and truncated</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-sky-500 mt-0.5" />
                    <span><span className="font-medium">Search retrieval</span> — AI queries indexed content via <code className="text-xs bg-muted px-1 rounded">ctx_search</code></span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-sky-500 mt-0.5" />
                    <span><span className="font-medium">Configurable</span> — per-client thresholds, retention, and indexing rules</span>
                  </li>
                </ul>
                <Link to="/docs/context-management" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-sky-500 hover:text-sky-400 transition-colors">
                  Learn more <span aria-hidden="true">&rarr;</span>
                </Link>
              </div>

              {/* Compressed Chat History */}
              <div className="group rounded-xl border bg-card p-6 hover:border-orange-500/50 transition-colors">
                <div className="flex items-center gap-2 mb-3">
                  <div className="h-8 w-8 rounded-lg bg-orange-500/10 flex items-center justify-center">
                    <Minimize2 className="h-4 w-4 text-orange-500" />
                  </div>
                  <span className="text-sm font-medium text-orange-500 uppercase tracking-wide">Prompt Compression</span>
                </div>
                <h3 className="text-xl font-bold tracking-tight">Compressed Chat History</h3>
                <p className="mt-2 text-sm text-muted-foreground">
                  LLMLingua-2 compresses older messages in chat histories by removing redundant tokens. Recent messages are preserved intact. Extractive only — zero hallucination risk.
                </p>
                <ul className="mt-4 space-y-2">
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">Past messages only</span> — recent messages preserved, older history compressed</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">Extractive</span> — keeps original tokens, no paraphrasing or generated text</span>
                  </li>
                  <li className="flex gap-2 text-sm">
                    <Check className="h-4 w-4 shrink-0 text-orange-500 mt-0.5" />
                    <span><span className="font-medium">Per-client config</span> — compression rate, min messages, preserved recents</span>
                  </li>
                </ul>
                <Link to="/docs/prompt-compression" className="mt-4 inline-flex items-center gap-1 text-sm font-medium text-orange-500 hover:text-orange-400 transition-colors">
                  Learn more <span aria-hidden="true">&rarr;</span>
                </Link>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* OLD CAROUSEL SECTIONS - COMMENTED OUT
      {/* Compatible Apps */}
      {/*<section className="border-b py-12 sm:py-16 bg-muted/30 overflow-hidden">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="mx-auto max-w-3xl text-center mb-10">
            <h2 className="text-2xl font-bold sm:text-3xl">Works With <i>bring-your-own-key</i> Apps</h2>
            <p className="mt-3 text-muted-foreground">
              Point any app that supports OpenAI-compatible API to LocalRouter.
            </p>
          </div>
        </div>
        <div className="group relative">
          <div className="flex gap-4 animate-scroll group-hover:[animation-play-state:paused]">
            {[...Array(2)].map((_, i) => (
              <div key={i} className="flex gap-4 shrink-0">
                ...
              </div>
            ))}
          </div>
        </div>
      </section>*/}

      {/* LLM Providers */}
      {/*<section className="border-b py-12 sm:py-16 overflow-hidden">
        ...
      </section>*/}

      {/* MCP Servers */}
      {/*<section className="border-b py-12 sm:py-16 bg-muted/30 overflow-hidden">
        ...
      </section>*/}
      {/* END OLD CAROUSEL SECTIONS */}

      {/* Memory */}
      <section className="border-b py-16 sm:py-24">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            <div>
              <div className="flex items-center gap-2 mb-4">
                <Brain className="h-5 w-5 text-pink-500" />
                <span className="text-sm font-medium text-pink-500 uppercase tracking-wide">Memory</span>
                <span className="ml-1 px-1.5 py-0.5 rounded-full text-[10px] font-medium bg-purple-100 text-purple-700 dark:bg-purple-900/30 dark:text-purple-400">
                  Experimental
                </span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Persistent Conversation Memory
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                LLMs recall past conversations across sessions. Per-client isolation with automatic transcript capture and semantic search via Zillis memsearch.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-pink-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Per-client isolation</span>
                    <p className="text-sm text-muted-foreground">Each client gets its own memory index and directory — no cross-client data leakage</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-pink-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Auto-capture</span>
                    <p className="text-sm text-muted-foreground">Transcripts saved automatically in MCP via LLM and Both client modes</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-pink-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Semantic recall</span>
                    <p className="text-sm text-muted-foreground">MemoryRecall virtual MCP tool with hybrid vector search across all past sessions</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-pink-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Session compaction</span>
                    <p className="text-sm text-muted-foreground">LLM-powered summarization at session boundaries — raw transcripts archived for re-compaction</p>
                  </div>
                </li>
              </ul>
              <Link to="/docs/memory" className="mt-6 inline-flex items-center gap-1 text-sm font-medium text-pink-500 hover:text-pink-400 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
            </div>
            {/* Visual: Memory recall flow */}
            <div className="relative overflow-x-auto">
              <div className="rounded-xl border-2 border-slate-700 bg-gradient-to-br from-pink-950 to-slate-900 p-6 shadow-2xl min-w-[420px]">
                {/* User message */}
                <div className="flex gap-3 mb-4">
                  <div className="h-7 w-7 rounded-full bg-blue-500/20 flex items-center justify-center shrink-0 mt-0.5">
                    <span className="text-blue-400 text-[10px] font-bold">U</span>
                  </div>
                  <div className="rounded-lg bg-blue-500/10 border border-blue-500/20 px-3 py-2">
                    <p className="text-white text-xs">What did we discuss about rate limiting last week?</p>
                  </div>
                </div>

                {/* Tool call: MemoryRecall */}
                <div className="ml-10 mb-4">
                  <div className="rounded-lg bg-pink-500/10 border border-pink-500/30 px-3 py-2">
                    <div className="flex items-center gap-2 mb-1.5">
                      <Brain className="h-3 w-3 text-pink-400" />
                      <span className="text-pink-400 text-[10px] font-mono font-medium">MemoryRecall</span>
                    </div>
                    <code className="text-[10px] text-slate-300 font-mono block">{"{ query: \"rate limiting configuration\" }"}</code>
                  </div>
                </div>

                {/* Retrieved memory */}
                <div className="ml-10 mb-4">
                  <div className="rounded-lg bg-slate-800/80 border border-slate-600 px-3 py-2">
                    <div className="flex items-center gap-2 mb-1.5">
                      <div className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
                      <span className="text-emerald-400 text-[10px] font-medium">Session from Mar 8</span>
                    </div>
                    <p className="text-slate-300 text-[10px] leading-relaxed">
                      Discussed per-client rate limits: 100 RPM for Cursor, 50 RPM for Cline. Set cost limit of $5/month for OpenAI provider. Configured token limits at 100k input / 8k output...
                    </p>
                  </div>
                </div>

                {/* Assistant response */}
                <div className="flex gap-3">
                  <div className="h-7 w-7 rounded-full bg-pink-500/20 flex items-center justify-center shrink-0 mt-0.5">
                    <span className="text-pink-400 text-[10px] font-bold">A</span>
                  </div>
                  <div className="rounded-lg bg-pink-500/10 border border-pink-500/20 px-3 py-2">
                    <p className="text-white text-xs">Last week you configured rate limits for two clients: Cursor at 100 RPM and Cline at 50 RPM, with a $5/month cost cap on OpenAI...</p>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Feature: Free-Tier Mode */}
      <section className="border-b py-16 sm:py-24 bg-muted/30">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            {/* Visual: Provider Free Tier Status */}
            <div className="relative order-2 lg:order-1 overflow-x-auto">
              <div className="rounded-xl border-2 border-slate-700 bg-gradient-to-br from-teal-950 to-slate-900 p-6 shadow-2xl min-w-[420px]">
                {/* Header */}
                <div className="flex items-center gap-2 mb-4">
                  <div className="h-2 w-2 rounded-full bg-teal-500 animate-pulse" />
                  <span className="text-teal-400 text-xs font-medium uppercase tracking-wide">Free-Tier Only</span>
                  <div className="ml-auto px-2 py-0.5 rounded bg-teal-500/20 border border-teal-500/30">
                    <span className="text-teal-400 text-[10px] font-mono">enabled</span>
                  </div>
                </div>

                {/* Provider list */}
                <div className="space-y-2.5">
                  {/* Ollama - always free */}
                  <div className="flex items-center gap-3 px-3 py-2 rounded-lg bg-white/5 border border-slate-700">
                    <div className="h-6 w-6 rounded bg-slate-700 flex items-center justify-center">
                      <span className="text-white text-[9px] font-bold">O</span>
                    </div>
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center justify-between">
                        <span className="text-white text-xs font-medium">Ollama</span>
                        <span className="text-emerald-400 text-[10px]">Always Free</span>
                      </div>
                      <div className="mt-1 h-1.5 rounded-full bg-slate-700 overflow-hidden">
                        <div className="h-full rounded-full bg-emerald-500" style={{ width: '100%' }} />
                      </div>
                    </div>
                  </div>

                  {/* Gemini - rate limited */}
                  <div className="flex items-center gap-3 px-3 py-2 rounded-lg bg-white/5 border border-slate-700">
                    <div className="h-6 w-6 rounded bg-blue-900/50 flex items-center justify-center">
                      <span className="text-blue-400 text-[9px] font-bold">G</span>
                    </div>
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center justify-between">
                        <span className="text-white text-xs font-medium">Gemini</span>
                        <span className="text-teal-400 text-[10px]">RPD: 82/250</span>
                      </div>
                      <div className="mt-1 h-1.5 rounded-full bg-slate-700 overflow-hidden">
                        <div className="h-full rounded-full bg-teal-500" style={{ width: '67%' }} />
                      </div>
                    </div>
                  </div>

                  {/* Groq - rate limited, low */}
                  <div className="flex items-center gap-3 px-3 py-2 rounded-lg bg-white/5 border border-slate-700">
                    <div className="h-6 w-6 rounded bg-orange-900/50 flex items-center justify-center">
                      <span className="text-orange-400 text-[9px] font-bold">G</span>
                    </div>
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center justify-between">
                        <span className="text-white text-xs font-medium">Groq</span>
                        <span className="text-amber-400 text-[10px]">RPM: 2/30</span>
                      </div>
                      <div className="mt-1 h-1.5 rounded-full bg-slate-700 overflow-hidden">
                        <div className="h-full rounded-full bg-amber-500" style={{ width: '7%' }} />
                      </div>
                    </div>
                  </div>

                  {/* OpenRouter - credit based, exhausted */}
                  <div className="flex items-center gap-3 px-3 py-2 rounded-lg bg-white/5 border border-red-900/50">
                    <div className="h-6 w-6 rounded bg-violet-900/50 flex items-center justify-center">
                      <span className="text-violet-400 text-[9px] font-bold">OR</span>
                    </div>
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center justify-between">
                        <span className="text-white text-xs font-medium">OpenRouter</span>
                        <span className="text-red-400 text-[10px]">$0.00 remaining</span>
                      </div>
                      <div className="mt-1 h-1.5 rounded-full bg-slate-700 overflow-hidden">
                        <div className="h-full rounded-full bg-red-500" style={{ width: '0%' }} />
                      </div>
                    </div>
                  </div>

                  {/* OpenAI - no free tier */}
                  <div className="flex items-center gap-3 px-3 py-2 rounded-lg bg-white/5 border border-slate-800 opacity-40">
                    <div className="h-6 w-6 rounded bg-slate-800 flex items-center justify-center">
                      <span className="text-slate-500 text-[9px] font-bold">OA</span>
                    </div>
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center justify-between">
                        <span className="text-slate-400 text-xs font-medium">OpenAI</span>
                        <span className="text-slate-500 text-[10px]">No Free Tier</span>
                      </div>
                      <div className="mt-1 h-1.5 rounded-full bg-slate-800" />
                    </div>
                  </div>
                </div>

                {/* Footer legend */}
                <div className="flex justify-center gap-4 mt-4 pt-3 border-t border-slate-700">
                  <div className="flex items-center gap-1.5">
                    <div className="h-2 w-2 rounded-full bg-emerald-500" />
                    <span className="text-slate-500 text-[10px]">Available</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <div className="h-2 w-2 rounded-full bg-amber-500" />
                    <span className="text-slate-500 text-[10px]">Low</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <div className="h-2 w-2 rounded-full bg-red-500" />
                    <span className="text-slate-500 text-[10px]">Exhausted</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <div className="h-2 w-2 rounded-full bg-slate-600" />
                    <span className="text-slate-500 text-[10px]">Skipped</span>
                  </div>
                </div>
              </div>

              {/* Exhaustion popup overlay */}
              <div className="absolute bottom-3 right-3 z-10 transform scale-[0.8] origin-bottom-right">
                <FreeTierFallbackDemo />
              </div>
            </div>
            <div className="order-1 lg:order-2">
              <div className="flex items-center gap-2 mb-4">
                <Coins className="h-5 w-5 text-teal-500" />
                <span className="text-sm font-medium text-teal-500 uppercase tracking-wide">Cost Control</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                Free-Tier Mode
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Add all your providers and let LocalRouter use only free-tier resources until they're exhausted. No surprise bills — the router automatically tracks each provider's free tier and skips exhausted ones.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-teal-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Provider-aware tracking</span>
                    <p className="text-sm text-muted-foreground">Handles rate-limited (Gemini, Groq), credit-based (OpenRouter, xAI), and always-free (Ollama) providers with a single toggle</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-teal-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Smart backoff</span>
                    <p className="text-sm text-muted-foreground">Reads rate limit headers from every provider. When one hits 429, it's skipped instantly — no wasted round-trips</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <Check className="h-5 w-5 shrink-0 text-teal-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Graceful exhaustion</span>
                    <p className="text-sm text-muted-foreground">When all free providers are at capacity, returns 429 with a <code className="text-xs bg-muted px-1 py-0.5 rounded">retry-after</code> header so clients know when to try again</p>
                  </div>
                </li>
              </ul>
              <Link to="/docs/model-selection-routing#free-tier-mode" className="mt-6 inline-flex items-center gap-1 text-sm font-medium text-teal-500 hover:text-teal-400 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
            </div>
          </div>
        </div>
      </section>

      {/* Feature: System One decisions */}
      <section className="border-b py-16 sm:py-24">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="grid gap-12 lg:grid-cols-2 lg:gap-16 items-center">
            {/* Visual: state + questions → probability bars */}
            <div className="relative order-2 overflow-x-auto">
              <div className="rounded-xl border-2 border-slate-700 bg-gradient-to-br from-slate-900 to-slate-950 p-4 shadow-2xl min-w-[420px]">
                <svg viewBox="0 0 560 262" className="w-full" role="img" aria-label="A support ticket and three typed questions go into a System One model, which returns probability bars: department billing 85 percent, urgency mostly high, refund requested 95 percent">
                  {/* State */}
                  <text x="20" y="18" fill="#a78bfa" fontSize="9" fontWeight="700" letterSpacing="1.5">STATE</text>
                  <rect x="20" y="26" width="190" height="72" rx="10" fill="rgba(255,255,255,0.04)" stroke="#475569" strokeWidth="1.5" />
                  <text x="32" y="48" fill="#e2e8f0" fontSize="11">&ldquo;I was charged twice</text>
                  <text x="32" y="65" fill="#e2e8f0" fontSize="11">this month and need a</text>
                  <text x="32" y="82" fill="#e2e8f0" fontSize="11">refund before Friday.&rdquo;</text>

                  {/* Questions */}
                  <text x="20" y="124" fill="#a78bfa" fontSize="9" fontWeight="700" letterSpacing="1.5">QUESTIONS</text>
                  <rect x="20" y="132" width="190" height="26" rx="13" fill="#1e1b4b" stroke="#6d28d9" strokeWidth="1.2" />
                  <text x="34" y="149" fill="#c4b5fd" fontSize="10" fontFamily="monospace">choice</text>
                  <text x="82" y="149" fill="#e2e8f0" fontSize="10">which department?</text>
                  <rect x="20" y="166" width="190" height="26" rx="13" fill="#1e1b4b" stroke="#6d28d9" strokeWidth="1.2" />
                  <text x="34" y="183" fill="#c4b5fd" fontSize="10" fontFamily="monospace">score</text>
                  <text x="82" y="183" fill="#e2e8f0" fontSize="10">how urgent?</text>
                  <rect x="20" y="200" width="190" height="26" rx="13" fill="#1e1b4b" stroke="#6d28d9" strokeWidth="1.2" />
                  <text x="34" y="217" fill="#c4b5fd" fontSize="10" fontFamily="monospace">noul</text>
                  <text x="82" y="217" fill="#e2e8f0" fontSize="10">refund requested?</text>

                  {/* inputs → model */}
                  <path d="M210,62 C228,62 222,120 238,120" fill="none" stroke="#8b5cf6" strokeWidth="1.5" opacity="0.8" />
                  <path d="M210,179 C228,179 222,140 238,140" fill="none" stroke="#8b5cf6" strokeWidth="1.5" opacity="0.8" />

                  {/* System One model */}
                  <rect x="238" y="98" width="82" height="64" rx="12" fill="#2e1065" stroke="#8b5cf6" strokeWidth="1.5" />
                  <text x="279" y="120" textAnchor="middle" fill="#ede9fe" fontSize="11" fontWeight="600">System One</text>
                  <text x="279" y="136" textAnchor="middle" fill="#a78bfa" fontSize="9">Jev · Ollaya · Kev</text>
                  <text x="279" y="150" textAnchor="middle" fill="#64748b" fontSize="8">or any chat model</text>

                  {/* model → answers */}
                  <path d="M320,122 C336,122 332,30 350,30" fill="none" stroke="#8b5cf6" strokeWidth="1.5" opacity="0.8" />
                  <path d="M320,130 C336,130 332,108 350,108" fill="none" stroke="#8b5cf6" strokeWidth="1.5" opacity="0.8" />
                  <path d="M320,138 C336,138 332,186 350,186" fill="none" stroke="#8b5cf6" strokeWidth="1.5" opacity="0.8" />

                  {/* Answer 1: choice */}
                  <text x="354" y="33" fill="#f8fafc" fontSize="10" fontWeight="600">department</text>
                  <text x="354" y="50" fill="#e2e8f0" fontSize="9">billing</text>
                  <rect x="410" y="43" width="104" height="8" rx="4" fill="#1e293b" />
                  <rect x="410" y="43" width="88" height="8" rx="4" fill="#8b5cf6" />
                  <text x="544" y="50" textAnchor="end" fill="#e2e8f0" fontSize="9">85%</text>
                  <text x="354" y="65" fill="#64748b" fontSize="9">technical</text>
                  <rect x="410" y="58" width="104" height="8" rx="4" fill="#1e293b" />
                  <rect x="410" y="58" width="10" height="8" rx="4" fill="#475569" />
                  <text x="544" y="65" textAnchor="end" fill="#64748b" fontSize="9">10%</text>
                  <text x="354" y="80" fill="#64748b" fontSize="9">sales</text>
                  <rect x="410" y="73" width="104" height="8" rx="4" fill="#1e293b" />
                  <rect x="410" y="73" width="5" height="8" rx="4" fill="#475569" />
                  <text x="544" y="80" textAnchor="end" fill="#64748b" fontSize="9">5%</text>

                  {/* Answer 2: score */}
                  <text x="354" y="111" fill="#f8fafc" fontSize="10" fontWeight="600">urgency</text>
                  <text x="544" y="111" textAnchor="end" fill="#a78bfa" fontSize="9">score 1.6 / 2</text>
                  <text x="354" y="128" fill="#64748b" fontSize="9">0 · can wait</text>
                  <rect x="410" y="121" width="104" height="8" rx="4" fill="#1e293b" />
                  <rect x="410" y="121" width="4" height="8" rx="4" fill="#475569" />
                  <text x="544" y="128" textAnchor="end" fill="#64748b" fontSize="9">4%</text>
                  <text x="354" y="143" fill="#64748b" fontSize="9">1 · normal</text>
                  <rect x="410" y="136" width="104" height="8" rx="4" fill="#1e293b" />
                  <rect x="410" y="136" width="31" height="8" rx="4" fill="#475569" />
                  <text x="544" y="143" textAnchor="end" fill="#64748b" fontSize="9">30%</text>
                  <text x="354" y="158" fill="#e2e8f0" fontSize="9">2 · today</text>
                  <rect x="410" y="151" width="104" height="8" rx="4" fill="#1e293b" />
                  <rect x="410" y="151" width="69" height="8" rx="4" fill="#8b5cf6" />
                  <text x="544" y="158" textAnchor="end" fill="#e2e8f0" fontSize="9">66%</text>

                  {/* Answer 3: yes/no */}
                  <text x="354" y="189" fill="#f8fafc" fontSize="10" fontWeight="600">refund requested</text>
                  <text x="354" y="206" fill="#e2e8f0" fontSize="9">yes</text>
                  <rect x="410" y="199" width="104" height="8" rx="4" fill="#1e293b" />
                  <rect x="410" y="199" width="99" height="8" rx="4" fill="#8b5cf6" />
                  <text x="544" y="206" textAnchor="end" fill="#e2e8f0" fontSize="9">95%</text>

                  <text x="449" y="244" textAnchor="middle" fill="#475569" fontSize="9">typed answers · calibrated probabilities</text>
                </svg>
              </div>
            </div>

            {/* Text */}
            <div className="order-1">
              <div className="flex items-center gap-2 mb-4">
                <Scale className="h-5 w-5 text-violet-500" />
                <span className="text-sm font-medium text-violet-500 uppercase tracking-wide">Typed decisions</span>
              </div>
              <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
                System One decisions
              </h2>
              <p className="mt-4 text-lg text-muted-foreground">
                Ask typed questions about a state (which option, what score, yes or no) and get calibrated probabilities back instead of text to parse. LocalRouter serves TypeSafe&apos;s System One API at <code className="text-sm bg-muted px-1 py-0.5 rounded">/v1/systemone</code>, so the TypeSafe SDK works by changing its base URL.
              </p>
              <ul className="mt-8 space-y-4">
                <li className="flex gap-3">
                  <Scale className="h-5 w-5 shrink-0 text-violet-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Native decision models</span>
                    <p className="text-sm text-muted-foreground">TypeSafe&apos;s hosted Jev, or Ollaya, Kev and Ollama decision models on your own machine</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <MessagesSquare className="h-5 w-5 shrink-0 text-violet-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Any chat model, translated</span>
                    <p className="text-sm text-muted-foreground">Chat models answer too, with probabilities from token logprobs where the provider returns them and from JSON otherwise</p>
                  </div>
                </li>
                <li className="flex gap-3">
                  <ShieldCheck className="h-5 w-5 shrink-0 text-violet-500 mt-0.5" />
                  <div>
                    <span className="font-medium">Same protections as chat</span>
                    <p className="text-sm text-muted-foreground">Guardrails, secret scanning, prompt compression and the Monitor all cover decision requests</p>
                  </div>
                </li>
              </ul>
            </div>
          </div>
        </div>
      </section>

      {/* Privacy */}
      <section className="border-b py-16 sm:py-24">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="mx-auto max-w-3xl text-center">
            <Shield className="mx-auto h-12 w-12 text-primary" />
            <h2 className="mt-4 text-2xl font-bold sm:text-3xl">Local-Only by Design</h2>
            <p className="mt-4 text-muted-foreground">
              Runs entirely on your machine. Zero telemetry, zero cloud sync, zero analytics.
              <br/>
              API keys and request payloads never leave your device.
            </p>
            <p className="mt-4 text-muted-foreground">
              Accounts you connect, such as Gmail through Google sign-in, are accessed directly from your
              computer, only to carry out the actions you and your AI tools request. Their data is never sent
              to us, sold, or used for advertising or model training.
            </p>
            <div className="mt-8 flex flex-wrap justify-center gap-4 text-sm text-muted-foreground">
              <div className="flex items-center gap-2">
                <Check className="h-4 w-4 text-primary" />
                No telemetry
              </div>
              <div className="flex items-center gap-2">
                <Check className="h-4 w-4 text-primary" />
                No cloud sync
              </div>
              <div className="flex items-center gap-2">
                <Check className="h-4 w-4 text-primary" />
                Open source
              </div>
              <div className="flex items-center gap-2">
                <Check className="h-4 w-4 text-primary" />
                Runs offline
              </div>
            </div>
            <div className="mt-6 flex flex-wrap items-center justify-center gap-x-6 gap-y-2 text-sm font-medium">
              <Link to="/docs/privacy-security" className="inline-flex items-center gap-1 text-primary hover:text-primary/80 transition-colors">
                Learn more <span aria-hidden="true">&rarr;</span>
              </Link>
              <Link to="/docs/privacy-policy" className="text-primary hover:text-primary/80 transition-colors">
                Privacy Policy
              </Link>
              <Link to="/docs/terms-of-service" className="text-primary hover:text-primary/80 transition-colors">
                Terms of Service
              </Link>
            </div>
          </div>
        </div>
      </section>

      {/* Research */}
      <section className="border-b py-16 sm:py-24 bg-muted/30">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="mx-auto max-w-3xl text-center mb-10">
            <FlaskConical className="mx-auto h-12 w-12 text-primary" />
            <h2 className="mt-4 text-2xl font-bold sm:text-3xl">Research</h2>
            <p className="mt-4 text-muted-foreground">
              Technical deep-dives into the novel approaches behind LocalRouter.
            </p>
          </div>
          <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3 max-w-4xl mx-auto">
            <Link to="/research/reversible-secret-redaction" className="group rounded-xl border bg-card p-5 hover:border-primary/50 transition-colors">
              <ShieldCheck className="h-5 w-5 text-primary mb-2" />
              <h3 className="font-semibold text-sm group-hover:text-primary transition-colors">Reversible Secret Redaction</h3>
              <p className="text-xs text-muted-foreground mt-1">OS-stored originals, self-describing references and restoration across model replies</p>
            </Link>
            <Link to="/research/mcp-via-llm" className="group rounded-xl border bg-card p-5 hover:border-primary/50 transition-colors">
              <Zap className="h-5 w-5 text-primary mb-2" />
              <h3 className="font-semibold text-sm group-hover:text-primary transition-colors">MCP via LLM</h3>
              <p className="text-xs text-muted-foreground mt-1">Server-side agentic orchestration for transparent MCP tool execution</p>
            </Link>
            <Link to="/research/unified-mcp-gateway" className="group rounded-xl border bg-card p-5 hover:border-primary/50 transition-colors">
              <Wrench className="h-5 w-5 text-primary mb-2" />
              <h3 className="font-semibold text-sm group-hover:text-primary transition-colors">Unified MCP Gateway</h3>
              <p className="text-xs text-muted-foreground mt-1">Aggregating multiple MCP servers with progressive catalog compression</p>
            </Link>
            <Link to="/research/json-healing" className="group rounded-xl border bg-card p-5 hover:border-primary/50 transition-colors">
              <Blocks className="h-5 w-5 text-primary mb-2" />
              <h3 className="font-semibold text-sm group-hover:text-primary transition-colors">Streaming JSON Healing</h3>
              <p className="text-xs text-muted-foreground mt-1">Single-pass O(n) streaming repair with minimal buffering</p>
            </Link>
          </div>
          <div className="text-center mt-6">
            <Link to="/research" className="inline-flex items-center gap-1 text-sm font-medium text-primary hover:text-primary/80 transition-colors">
              View all research <span aria-hidden="true">&rarr;</span>
            </Link>
          </div>
        </div>
      </section>

      {/* CTA */}
      <section className="py-16 sm:py-24">
        <div className="mx-auto max-w-7xl px-4 sm:px-6 lg:px-8">
          <div className="mx-auto max-w-3xl text-center">
            <h2 className="text-2xl font-bold sm:text-3xl">Get Started</h2>
            <p className="mt-4 text-muted-foreground">
              Download, configure providers, point your apps to <code className="text-sm bg-muted px-1 rounded">localhost:3625</code>.
            </p>
            <div className="mt-8">
              <Button asChild size="xl">
                <Link to="/download">
                  Download
                  <span className="ml-3 flex items-center gap-1.5">
                    <img src="/icons/apple.svg" alt="macOS" className="h-4 w-4 fill-current" style={{ filter: 'invert(1)' }} />
                    <img src="/icons/microsoft-windows.svg" alt="Windows" className="h-4 w-4 fill-current" style={{ filter: 'invert(1)' }} />
                    <img src="/icons/penguin.svg" alt="Linux" className="h-4 w-4 fill-current" style={{ filter: 'invert(1)' }} />
                  </span>
                </Link>
              </Button>
            </div>
          </div>
        </div>
      </section>
    </div>
  )
}
