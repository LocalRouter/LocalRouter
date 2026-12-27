import { expect, test } from '@playwright/test'
import { nodeTarget, permissionsByNode, skillNode, sourceNode, toolNode } from '../../../src/utils/skill-permission-nodes'

test('names with "__" keep their level and key', () => {
  expect(nodeTarget(skillNode('a__b'))).toEqual({ level: 'skill', key: 'a__b' })
  expect(nodeTarget(toolNode('x', 'skill_x___init__'))).toEqual({ level: 'tool', key: 'x__skill_x___init__' })
  expect(nodeTarget(toolNode('a__b', 'run'))).toEqual({ level: 'tool', key: 'a__b__run' })
  expect(nodeTarget(sourceNode('/home/me/skills__old:v2'))).toEqual({ level: 'source', key: '/home/me/skills__old:v2' })
  expect(nodeTarget('group:marketplace')).toBeNull()
})

test('a stored permission shows on the row that sets it', () => {
  const states = permissionsByNode({
    global: 'ask',
    sources: { '/skills': 'ask' },
    skills: { 'a__b': 'off' },
    tools: { 'a__b__run': 'allow', 'x__skill_x___init__': 'off' },
  })
  expect(states).toEqual({
    [sourceNode('/skills')]: 'ask',
    [skillNode('a__b')]: 'off',
    [toolNode('a__b', 'run')]: 'allow',
    [toolNode('x', 'skill_x___init__')]: 'off',
  })
  expect(permissionsByNode({ global: 'allow', skills: {}, tools: {} })).toEqual({})
})
