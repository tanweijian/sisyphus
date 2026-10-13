import type { VueWrapper } from '@vue/test-utils'

/** Open the rendered selector and choose its next option with the keyboard. */
export async function selectNextOption(wrapper: VueWrapper, selector: string): Promise<void> {
  const selection = wrapper.get(`${selector} .n-base-selection`)
  await selection.trigger('keydown', { key: 'ArrowDown' })
  await selection.trigger('keydown', { key: 'ArrowDown' })
  await selection.trigger('keydown', { key: 'Enter' })
}
