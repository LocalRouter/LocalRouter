import { test, expect } from '@playwright/test'
import { givenAnswers, initialAnswers, requestEnded } from '../../../src/utils/elicitation'

const schema = {
  type: 'object',
  required: ['confirm', 'name'],
  properties: {
    confirm: { type: 'boolean' },
    notify: { type: 'boolean', default: true },
    name: { type: 'string' },
    nickname: { type: 'string', default: 'Ann' },
    age: { type: 'integer' },
  },
}

test('a switch that is not touched answers what it shows', () => {
  expect(givenAnswers(schema, initialAnswers(schema))).toEqual({ confirm: false, notify: true, nickname: 'Ann' })
})

test('fields that were left empty are not sent, unless they are required', () => {
  const answers = { ...initialAnswers(schema), name: '', nickname: '', age: null }
  expect(givenAnswers(schema, answers)).toEqual({ confirm: false, notify: true, name: '' })
  expect(givenAnswers(null, { value: 'x' })).toEqual({ value: 'x' })
})

test('only a request that is gone cannot be answered again', () => {
  expect(requestEnded('Invalid parameters: Elicitation request 12-ab not found or expired')).toBe(true)
  expect(requestEnded('Invalid parameters: Sampling approval request 12-ab not found')).toBe(true)
  expect(requestEnded('Elicitation response does not match the requested schema: "x" is not of type "integer"')).toBe(false)
})
