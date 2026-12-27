import { expect, test } from '@playwright/test'
import { componentRenderer } from './render-component'

// A row that takes every touch for itself makes the list impossible to scroll on a phone.
for (const [file, name, props] of [
  ['src/components/strategy/ThreeZoneModelSelector', 'ThreeZoneModelSelector', {
    enabledModels: [['openai', 'gpt-5']], secondaryModels: [], showSecondaryZone: false,
  }],
  ['src/components/strategy/DragThresholdModelSelector', 'DragThresholdModelSelector', {
    enabledModels: [['openai', 'gpt-5']],
  }],
] as const) {
  test(`${name}: a swipe over a model row scrolls the list`, async () => {
    const render = await componentRenderer(file, name)
    const html = render({ availableModels: [{ id: 'gpt-5', provider: 'openai' }], onChange() {}, ...props })
    expect(html).toContain('gpt-5')
    expect(html).not.toContain('touch-none')
    expect(html).toContain('touch-manipulation')
  })
}
