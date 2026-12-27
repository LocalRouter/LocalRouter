import { test, expect } from '@playwright/test'
import { joinCommand, resolveMcpCreateTransport, resolveTemplateCommand, withHomeDir } from '../../../src/utils/mcp-create-transport'
import type { McpServerTemplate } from '../../../src/components/mcp/McpServerTemplates'

const base: McpServerTemplate = {
  id: 'test', name: 'Test', description: '', category: 'development', icon: 'server',
  transport: 'Stdio', authMethod: 'none', command: 'server',
}

test('custom and marketplace commands keep environment and working directory', () => {
  expect(resolveMcpCreateTransport(null, {}, 'Stdio', 'server --flag', { API_KEY: 'secret' }, ' /project ', '')).toEqual({
    type: 'stdio', command: 'server --flag', env: { API_KEY: 'secret' }, cwd: '/project',
  })
  expect(resolveMcpCreateTransport(null, {}, 'Stdio', 'server', {}, ' ', '').cwd).toBeNull()
})

test('template tests use resolved arguments and environment rather than manual form values', () => {
  const template: McpServerTemplate = { ...base, args: ['--project', '{{project}}'], fields: [
    { id: 'project', type: 'arg', label: '', placeholder: '' },
    { id: 'API_KEY', type: 'env_var', label: '', placeholder: '' },
  ] }
  expect(resolveMcpCreateTransport(template, { project: 'demo', API_KEY: 'secret' }, 'Stdio', 'ignored', { OTHER: 'ignored' }, '', '')).toEqual({
    type: 'stdio', command: 'server --project demo', env: { API_KEY: 'secret' }, cwd: null,
  })
})

test('HTTP template tests use the same resolved query parameters as creation', () => {
  const template: McpServerTemplate = { ...base, transport: 'Sse', url: 'https://example.com/mcp', fields: [
    { id: 'tools', type: 'query', label: '', placeholder: '' },
  ] }
  expect(resolveMcpCreateTransport(template, { tools: 'search,read' }, 'Sse', '', {}, '', 'https://ignored.test')).toEqual({
    type: 'http_sse', url: 'https://example.com/mcp?tools=search,read', headers: {},
  })
})

test('custom HTTP URL is preserved without persisting test credentials in the transport', () => {
  expect(resolveMcpCreateTransport(null, {}, 'Sse', '', {}, '', 'https://example.com/mcp')).toEqual({
    type: 'http_sse', url: 'https://example.com/mcp', headers: {},
  })
})

test('each template value reaches the server as one unchanged argument', () => {
  const template: McpServerTemplate = { ...base, args: ['-y', 'fs', '{{dir}}', '--ref={{ref}}'], fields: [
    { id: 'dir', type: 'arg', label: '', placeholder: '' },
    { id: 'ref', type: 'arg', label: '', placeholder: '' },
  ] }
  const command = (dir: string, ref = 'abc') => resolveMcpCreateTransport(template, { dir, ref }, 'Stdio', '', {}, '', '').command
  expect(command('/Users/me/docs')).toBe('server -y fs /Users/me/docs --ref=abc')
  expect(command('/Users/me/My Documents')).toBe("server -y fs '/Users/me/My Documents' --ref=abc")
  expect(command('C:\\Users\\me\\docs')).toBe("server -y fs 'C:\\Users\\me\\docs' --ref=abc")
  expect(command("it's $& $$ \"x\"", 'a b')).toBe(`server -y fs 'it'\\''s $& $$ "x"' '--ref=a b'`)
  expect(command('')).toBe('server -y fs --ref=abc')
  // What is shown is what is saved, with the fields that still need a value.
  expect(resolveTemplateCommand(template, { ref: 'a b' }, { showPlaceholders: true })).toBe("server -y fs {{dir}} '--ref=a b'")
})

test('a program and arguments stored apart become one command line', () => {
  expect(joinCommand(['C:\\Program Files\\node.exe', 'run me', '-y', ''])).toBe("'C:\\Program Files\\node.exe' 'run me' -y ''")
})

test('a template that offers the home directory gets its path', () => {
  const template: McpServerTemplate = { ...base, args: ['--root={{HOME_DIR}}', '{{dir}}'], fields: [
    { id: 'dir', type: 'arg', label: '', placeholder: '', defaultValue: '{{HOME_DIR}}' },
    { id: 'ref', type: 'arg', label: '', placeholder: '' },
  ] }
  const resolved = withHomeDir(template, 'C:\\Users\\A $& B')
  expect(resolved.args).toEqual(['--root=C:\\Users\\A $& B', '{{dir}}'])
  expect(resolved.fields?.map(field => field.defaultValue)).toEqual(['C:\\Users\\A $& B', undefined])
  expect(withHomeDir(template, null)).toBe(template)
})
