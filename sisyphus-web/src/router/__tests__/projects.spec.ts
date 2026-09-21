import { describe, expect, it } from 'vitest'

import { router } from '@/router'

describe('项目库路由', () => {
  it('列表为独立集合入口，项目详情和流水线子资源保留各自标题', () => {
    expect(router.resolve('/projects')).toMatchObject({
      name: 'projects',
      meta: { title: 'routes.projects' },
    })
    expect(router.resolve('/projects/demo')).toMatchObject({
      name: 'project-detail',
      meta: { title: 'routes.projectDetail' },
    })
    expect(router.resolve('/projects/demo/pipelines/main/builds/1')).toMatchObject({
      name: 'build-detail',
      meta: { title: 'routes.buildDetail' },
    })
  })

  it('项目交付工作台的四个子路由可深链且不吞掉既有单 Pipeline 路由', () => {
    expect(router.resolve('/projects/demo')).toMatchObject({ name: 'project-detail' })
    expect(router.resolve('/projects/demo/pipelines')).toMatchObject({ name: 'project-pipelines' })
    expect(router.resolve('/projects/demo/builds')).toMatchObject({ name: 'project-builds' })
    expect(router.resolve('/projects/demo/settings')).toMatchObject({ name: 'project-settings' })
    expect(router.resolve('/projects/demo/pipelines/main')).toMatchObject({ name: 'pipeline-edit' })
  })
})
