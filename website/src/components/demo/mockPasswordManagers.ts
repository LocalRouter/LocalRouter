import type {
  ContinuePasswordManagerUnlockParams,
  CreatePasswordManagerParams,
  PasswordManagerInfo,
  PasswordManagerKind,
  PasswordManagerParams,
  PasswordManagerSignInParams,
  PasswordManagerSignInStep,
  PasswordManagerStatus,
  PasswordManagerTool,
  PasswordManagerWrites,
  UnlockPasswordManagerParams,
  UpdatePasswordManagerParams,
} from '@app/types/tauri-commands'
import { emit } from '@tauri-apps/api/event'
// Written by a test of lr-core, from what the app knows.
import known from './passwordManagers.json'

const kinds = known.kinds as unknown as Omit<PasswordManagerKind, 'installed'>[]
/** All but one, to show how it is installed */
export const installedPrograms = new Set(kinds.map(({ program }) => program).filter((program) => program !== 'keeper'))

const LEVELS: PasswordManagerWrites[] = ['nothing', 'new_items', 'everything']
/** Those it can do, as `tools` in crates/lr-core/src/passwords/server.rs */
function toolsOf(kind: string): PasswordManagerTool[] {
  const level = LEVELS.indexOf(kinds.find(({ id }) => id === kind)?.writes ?? 'nothing')
  return (known.tools as PasswordManagerTool[]).filter(({ writes }) => LEVELS.indexOf(writes) <= level)
}

/** A connection, and the account it is signed in to. */
interface Connection {
  info: PasswordManagerInfo
  account: string | null
  server: string | null
}
const connections = new Map<string, Connection>()

const slug = (name: string) => name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '')
const changed = () => void emit('password-managers-changed')

function connect(id: string, kind: string, name: string, options: Record<string, string>): Connection {
  const connection: Connection = {
    info: {
      id, type: kind, name, options, slug: slug(name), enabled: true, unlocked: false,
      lock: { after: { minutes: 15 }, on_idle: false, on_sleep: true, on_screen_lock: true },
      tools: toolsOf(kind),
    },
    // A file is opened without signing in.
    account: kinds.find(({ id }) => id === kind)?.sign_in.length ? null : options.file || name,
    server: null,
  }
  connections.set(id, connection)
  return connection
}
/** Of the known secrets and client permissions of the demo, too. */
export const DEMO_PASSWORD_MANAGER = 'demo-bitwarden'
Object.assign(connect(DEMO_PASSWORD_MANAGER, 'bitwarden', 'Bitwarden', {}), {
  account: 'you@example.com', server: 'https://vault.bitwarden.com',
}).info.unlocked = true

/** Whether a secret is typed in to unlock it, and not its own app asked. */
const byToken = ({ options }: PasswordManagerInfo) => ['service_account', 'token'].includes(options?.login ?? '')

function unlockedWith(info: PasswordManagerInfo): string | null {
  switch (info.type) {
    case 'onepassword': return byToken(info) ? 'Service account token' : null
    case 'keepass':
    case 'lastpass':
    case 'keeper': return 'Master password'
    case 'protonpass': return byToken(info) ? 'Personal access token' : 'Passcode you chose for LocalRouter'
    default: return 'Password of the vault'
  }
}

function find(args?: { id: string }): Connection {
  const connection = args && connections.get(args.id)
  if (!connection) throw 'This password manager is no longer set up'
  return connection
}

export const mockPasswordManagers = {
  'list_password_manager_kinds': (): PasswordManagerKind[] => kinds.map(kind => ({ ...kind, installed: installedPrograms.has(kind.program) })),
  'list_password_managers': (): PasswordManagerInfo[] => [...connections.values()].map(({ info }) => structuredClone(info)),
  'get_password_manager_status': (args?: PasswordManagerParams): PasswordManagerStatus => {
    const { info, account, server } = find(args)
    const { after } = info.lock
    return {
      state: !account ? 'signed_out' : info.unlocked ? 'unlocked' : 'locked',
      account: { name: account, server },
      problem: null,
      locks_in: info.unlocked && typeof after === 'object' ? after.minutes * 60 : null,
      app: !!kinds.find(({ id }) => id === info.type)?.app_unlock && !byToken(info),
      password: unlockedWith(info),
    }
  },
  'create_password_manager': (args?: CreatePasswordManagerParams): PasswordManagerInfo => {
    const kind = kinds.find(({ id }) => id === args?.kind)
    if (!args || !kind) throw `This version of LocalRouter does not know the password manager "${args?.kind}"`
    const wanted = args.name?.trim() || kind.name
    const taken = new Set([...connections.values()].map(({ info }) => info.slug))
    let name = wanted
    for (let n = 2; taken.has(slug(name)); n++) name = `${wanted} ${n}`
    const { info } = connect(crypto.randomUUID(), kind.id, name, args.options)
    changed()
    return structuredClone(info)
  },
  'update_password_manager': (args?: UpdatePasswordManagerParams): PasswordManagerInfo => {
    const connection = find(args)
    const { changes } = args!
    if (!changes.name.trim()) throw 'A password manager needs a name'
    Object.assign(connection.info, structuredClone(changes), { name: changes.name.trim(), slug: slug(changes.name) })
    if (!changes.enabled) connection.info.unlocked = false
    changed()
    return structuredClone(connection.info)
  },
  'delete_password_manager': (args?: PasswordManagerParams): void => {
    connections.delete(find(args).info.id)
    changed()
  },
  'password_manager_sign_in': (args?: PasswordManagerSignInParams): PasswordManagerSignInStep => {
    const connection = find(args)
    const { form, values } = args!
    if (form === 'browser') {
      return {
        step: 'form', id: 'wait', title: 'Sign in to Proton', fields: [],
        description: 'Open the page, sign in there, and come back.',
        url: 'https://account.proton.me/',
      }
    }
    // Keeper does not know the computer yet.
    if (connection.info.type === 'keeper' && form === 'password') {
      connection.server = values.email
      return {
        step: 'form', id: 'approve', title: 'Approve this computer', url: null,
        description: 'Keeper does not know this computer yet, or wants it approved again. Choose how to approve it.',
        fields: [{
          key: 'method', label: 'Approve it with', secret: false, optional: false, placeholder: '', help: '',
          choices: [['1', 'Email with a link and a code'], ['2', 'Notification on another device with Keeper'], ['3', 'Two-step code']],
        }],
      }
    }
    if (form === 'approve') {
      return {
        step: 'form', id: 'approved', title: 'Approve this computer', url: null,
        description: `Keeper sent an email to ${connection.server}. Open the link in it, or enter its code here. Then continue.`,
        fields: [{ key: 'code', label: 'Code', secret: false, optional: true, placeholder: '', help: '', choices: [] }],
      }
    }
    if (form === 'approved') {
      connection.account = connection.server
      connection.server = null
      connection.info.unlocked = true
      changed()
      return { step: 'done' }
    }
    connection.account = values.email || values.client_id || connection.info.name
    connection.server = values.server || null
    connection.info.unlocked = true
    changed()
    return { step: 'done' }
  },
  'password_manager_cancel_sign_in': (): void => undefined,
  'password_manager_sign_out': (args?: PasswordManagerParams): void => {
    const connection = find(args)
    connection.account = null
    connection.info.unlocked = false
    changed()
  },
  'unlock_password_manager': (args?: UnlockPasswordManagerParams): PasswordManagerSignInStep => {
    find(args).info.unlocked = true
    changed()
    return { step: 'done' }
  },
  'continue_password_manager_unlock': (args?: ContinuePasswordManagerUnlockParams): PasswordManagerSignInStep => {
    find(args).info.unlocked = true
    changed()
    return { step: 'done' }
  },
  'lock_password_manager': (args?: PasswordManagerParams): void => {
    find(args).info.unlocked = false
    changed()
  },
}
