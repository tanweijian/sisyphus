import { afterEach, describe, expect, it } from 'vitest'

import { i18n, setLocale } from '@/i18n'

describe('i18n messages', () => {
  afterEach(() => {
    setLocale('zh-CN')
  })

  it('renders static and interpolated messages in both locales', () => {
    setLocale('zh-CN')
    expect(i18n.global.t('app.name')).toBe('Sisyphus')
    expect(i18n.global.t('projects.deleteConfirm', { name: 'demo' })).toContain(
      '确认删除项目 demo',
    )

    setLocale('en-US')
    expect(i18n.global.t('app.name')).toBe('Sisyphus')
    expect(i18n.global.t('projects.deleteConfirm', { name: 'demo' })).toContain(
      'Delete project demo',
    )
  })

  it('selects the English singular and plural message forms', () => {
    setLocale('en-US')

    expect(i18n.global.t('projects.pipelineCount', 1)).toBe('1 pipeline')
    expect(i18n.global.t('projects.pipelineCount', 2)).toBe('2 pipelines')
  })
})
